//! `sparkles` — Fuseki-compatible server and Jena-style command line tools
//! (`serve` ≈ fuseki-server, `load` ≈ tdb2.tdbloader, `query` ≈ tdb2.tdbquery / arq,
//! `update` ≈ tdb2.tdbupdate, `dump` ≈ tdb2.tdbdump, `compact`, `backup`, `stats`,
//! `infer` ≈ riot --infer, `shacl` ≈ jena `shacl validate`, `shex` ≈ jena `shex
//! validate|parse`).

mod algo_cmd;
#[cfg(feature = "backup")]
mod backup_cmd;
mod branch_cmd;
mod check_cmd;
mod cli_docs;
mod cli_target;
mod cli_update;
mod compaction_cmd;
mod config_cmd;
mod csv_cmd;
mod dataset_cmd;
mod describe_cmd;
mod dump_cmd;
mod geo_index_cmd;
mod git_cmd;
mod index_cmd;
mod map_cmd;
mod migrate_cmd;
mod models_cmd;
mod notify_cmd;
#[cfg(feature = "ontology")]
mod ontology_chain;
#[cfg(feature = "ontology")]
mod ontology_cmd;
mod openapi;
mod patch_cmd;
#[cfg(feature = "auth")]
mod ping_cmd;
mod queries_cmd;
mod quota_cmd;
#[cfg(feature = "auth")]
mod resources_cmd;
mod secrets_cmd;
mod settings_cmd;
mod shex_cmd;
#[cfg(feature = "text-cjk-dict")]
mod text_dict_cmd;
mod tools;
mod ui;
#[cfg(any(feature = "shacl", feature = "shex"))]
mod validation_cmd;
mod vector_cmd;
mod views_cmd;

#[cfg(feature = "fmt")]
use sparkles_lsp::{fmt, lsp};
#[cfg(feature = "memory")]
use sparkles_mcp::memory_cmd;
#[cfg(feature = "mcp")]
use sparkles_mcp::{ask, graphrag, ingest, mcp};
#[cfg(feature = "backup")]
use sparkles_runtime::backup;
#[cfg(feature = "graphql")]
use sparkles_runtime::graphql;
#[cfg(all(test, not(feature = "mcp"), feature = "auth"))]
use sparkles_runtime::graphrag;
#[cfg(feature = "auth")]
use sparkles_runtime::remote;
pub use sparkles_runtime::replication;
#[cfg(feature = "shacl")]
use sparkles_runtime::shacl;
#[cfg(feature = "tls")]
use sparkles_runtime::tls;
#[cfg(feature = "shex")]
use sparkles_runtime::validation_common;
use sparkles_runtime::{
    THREAD_STACK, alloc, assistant, audit, auth, clone, compaction, compress, config_watch, cpus,
    exposure, fuseki_config, geo, git_sync, governance, jobs, model_store, models, notify, obs,
    otel, outbound, parse_duration_ms, prewarm, ratelimit, rdfs, reasoning, resources,
    server_memory, settings, shutdown, startup, state, vector, warm, watches, write_validation,
};
#[cfg(all(test, feature = "auth"))]
use sparkles_runtime::{evidence, projection};

mod http {
    pub use sparkles_runtime::http::*;

    /// Full HTTP router with web UI and (when enabled) MCP/Ask/Explain/Ingest/GraphRAG routes.
    pub fn router(state: std::sync::Arc<crate::state::AppState>) -> axum::Router {
        #[cfg(feature = "mcp")]
        sparkles_mcp::install_hooks(&state);
        let extra = sparkles_runtime::http::ExtraRoutes::new(crate::ui::routes());
        #[cfg(feature = "mcp")]
        let extra = extra.merge(sparkles_mcp::routes(&state));
        sparkles_runtime::http::router_with_extra(state, extra)
    }

    #[cfg(test)]
    mod router_tests;
}

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use sparkles::io::Source;
use sparkles::sparql::results::{self, SolutionsFormat};
use sparkles::sparql::{QueryKind, QueryOptions};
use sparkles::store::{Store, StoreOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "sparkles",
    version,
    defer(cli_docs::group_root_help),
    about = "High-performance RDF/SPARQL database (Jena/Fuseki compatible)"
)]
struct Cli {
    /// Defaults for the cache sizes (and, with `serve`, the query memory limits): `default`
    /// or `small` for constrained hosts. A flag given on the command line overrides it.
    #[arg(long, global = true, value_enum, default_value_t = server_memory::Profile::Default)]
    memory_profile: server_memory::Profile,
    /// Block cache size in MiB, for the whole server (default 1024, `small`: 256)
    #[arg(long, global = true)]
    cache_mb: Option<u64>,
    /// Query result cache size in MiB, for the whole server (0 disables it; default 256,
    /// `small`: 64)
    #[arg(long, global = true)]
    result_cache_mb: Option<u64>,
    /// Derived reasoning table cache in MiB, shared by the process (0 disables it;
    /// default 256 for either memory profile)
    #[cfg(feature = "reasoning")]
    #[arg(long, global = true, default_value_t = 256,
        value_parser = clap::value_parser!(u64).range(..=(u64::MAX >> 20)))]
    derived_table_cache_mb: u64,
    /// Cache of remote SERVICE results (`SERVICE <cache:…>`) for the whole server, in MiB
    /// (0 disables it; default 64, `small`: 16)
    #[arg(long, global = true)]
    service_cache_mb: Option<u64>,
    /// Seconds a cached remote SERVICE result answers after it was stored, unless the
    /// dataset's service-cache.json says otherwise (0: until it is evicted)
    #[arg(long, global = true, value_name = "SECS", default_value_t = sparkles::sparql::svccache::DEFAULT_TTL.as_secs())]
    service_cache_ttl: u64,
    /// The disk a persistent dataset's SERVICE cache may take, in MiB, when its
    /// service-cache.json sets disk without diskMb (0: no disk tier)
    #[arg(long, global = true, value_name = "N", default_value_t = 256,
        value_parser = clap::value_parser!(u64).range(..=(u64::MAX >> 20)))]
    service_cache_disk_mb: u64,
    /// Let callers with admin on a dataset remove their entries of its SERVICE cache
    /// with se:cacheRm (Jena's enableMgmt)
    #[arg(long, global = true)]
    service_cache_mgmt: bool,
    /// Treat the default graph as the union of all named graphs
    #[arg(long, global = true)]
    union_default_graph: bool,
    /// How aggregates treat errors and values that are not strings: jena (MIN and MAX
    /// over an error are unbound, the default), sparkles (MIN and MAX pass over errors)
    /// or spec (the literal SPARQL reading). `serve` uses it for the datasets without a
    /// setting of their own, and `query` and `update` for their one request
    #[arg(long, global = true, value_name = "READING",
        value_parser = ["jena", "sparkles", "spec"])]
    aggregate_errors: Option<String>,
    /// Memory for materialized past states (point-in-time reads), for the whole server,
    /// in MiB (default 512, `small`: 128)
    #[arg(long, global = true)]
    history_cache_mb: Option<u64>,
    /// Memory for packed vectors and HNSW graphs (`spk:vectorSearch`, vector indexes),
    /// per index generation, in MiB
    #[arg(long, global = true, default_value_t = 4096)]
    vector_memory_mb: u64,
    /// Threads that graph algorithms (`SERVICE algo:…`) may use together, shared by all
    /// calls (0: half the cores)
    #[arg(long, global = true, default_value_t = 0)]
    algo_threads: usize,
    /// Threads one graph-algorithm call may take
    #[arg(long, global = true, default_value_t = 4)]
    algo_max_threads_per_call: usize,
    /// Memory for built projections of graph algorithms, shared by all datasets, in MiB (0
    /// disables the cache)
    #[arg(long, global = true, default_value_t = 256)]
    algo_cache_mb: u64,
    /// Most nodes `algo:betweenness` runs on without `algo:samples`
    #[arg(long, global = true, default_value_t = 100_000)]
    algo_exact_betweenness_max: usize,
    /// Old index generations named snapshots may keep per dataset
    #[arg(long, global = true, default_value_t = 8)]
    history_max_generations: usize,
    /// Do not record the change log that history queries read, unless a dataset's
    /// settings turn it on
    #[arg(long, global = true)]
    no_change_log: bool,
    /// The most disk a dataset's change log may use, in MiB (0: unlimited); a dataset's
    /// settings override it
    #[arg(long, global = true, default_value_t = 1024)]
    change_log_mb: u64,
    /// Named snapshots per dataset
    #[arg(long, global = true, default_value_t = 256)]
    max_snapshots: usize,
    /// Branches per dataset, main included
    #[arg(long, global = true, default_value_t = sparkles::branch::DEFAULT_MAX_BRANCHES)]
    max_branches: usize,
    /// The most upstream log segments a new branch links before it is built as its own
    /// index instead
    #[arg(long, global = true, default_value_t = sparkles::branch::DEFAULT_MAX_BRANCH_DEPTH)]
    max_branch_depth: usize,
    /// Prefixes per dataset (0: unlimited); a new one past it is refused, and loaded
    /// data stops adding its prefixes
    #[arg(long, global = true, default_value_t = sparkles::store::DEFAULT_MAX_PREFIXES)]
    max_prefixes: usize,
    /// Default to skipping predicate patterns in new generations, unless dataset settings
    /// enable them
    #[arg(long, global = true)]
    no_patterns: bool,
    /// Memory in MiB for the distinct predicate patterns while a generation is built; a
    /// generation that needs more is built without them
    #[arg(long, global = true, default_value_t = 1024)]
    pattern_memory_mb: usize,
    /// Default vocabulary codec for new generations: `front` or `fsst`. Dataset settings
    /// can override it. Standalone rebuilds without a codec setting keep the current codec
    #[arg(long, global = true)]
    vocab_codec: Option<sparkles::builder::VocabCodec>,
    /// Write without write-time validation (load, update, infer)
    #[arg(long, global = true)]
    no_validate: bool,
    /// Record a change digest with every commit of the databases this command opens
    /// (a database keeps the setting once it is on)
    #[arg(long, global = true)]
    commit_digests: bool,
    /// The most a write-ahead log grows ahead of its commits at once, in KiB, as zero
    /// bytes written and synced in advance (0: no preallocation; each commit appends).
    /// A commit that overwrites preallocated bytes syncs its data without a file-system
    /// journal commit, which on ext4 and XFS takes a fraction of the time
    #[arg(long, global = true, default_value_t = sparkles::store::DEFAULT_WAL_PREALLOC_BYTES >> 10)]
    wal_prealloc_kb: u64,
    /// Commit each write with its own synchronization instead of letting concurrent
    /// commits share one (group commit, on by default). SPARKLES_GROUP_COMMIT=off does the
    /// same
    #[arg(long, global = true)]
    no_group_commit: bool,
    /// Log format on stderr: text, or json (one object per line)
    #[arg(long, global = true, value_enum, default_value_t = LogFormat::Text)]
    log_format: LogFormat,
    /// GeoSPARQL: projected CRSs to support beyond the built-in ones, as a JSON file
    /// mapping CRS IRIs to proj4 definitions:
    /// {"<IRI>": {"proj4": "+proj=…", "axis": "en" | "ne"}}
    #[arg(long, global = true, env = "SPARKLES_GEO_CRS", value_name = "FILE")]
    geo_crs: Option<PathBuf>,
    /// The branch to work on, for query, update, load, dump, log, diff, snapshot,
    /// compact, stats, clone and backup create (default: main)
    #[arg(long, global = true, value_name = "NAME")]
    branch: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum ShaclCmd {
    /// Validate a database or data files against a SHACL shapes graph. Exits with
    /// status 1 when the data does not conform
    Validate(ShaclValidateArgs),
    /// Read shapes files, check that they are well-formed SHACL, and print them in
    /// another syntax (Jena's `shacl parse`); several files are printed one after
    /// another, each after a `# FILE` header
    #[command(visible_aliases = ["p", "print"])]
    Parse {
        /// Shapes files (`-` for stdin; `.gz` allowed)
        #[arg(required = true, value_name = "FILE")]
        files: Vec<PathBuf>,
        /// Output syntax: shaclc (or compact), turtle, nt, jsonld or rdfxml
        #[arg(long, default_value = "shaclc", value_name = "SYNTAX")]
        out: String,
        /// Input syntax, when the file name does not say (stdin): shaclc, turtle, nt,
        /// jsonld, rdfxml, trig or nquads; default: by extension, else Turtle
        #[arg(long = "in", value_name = "SYNTAX")]
        input: Option<String>,
        /// Base IRI for relative IRIs (default: the file's location)
        #[arg(long, value_name = "IRI")]
        base: Option<String>,
    },
}

#[derive(clap::Args)]
struct ShaclValidateArgs {
    /// Database directory
    #[arg(long)]
    loc: Option<PathBuf>,
    /// Data files to validate (loaded into memory)
    #[arg(long)]
    data: Vec<PathBuf>,
    /// Shapes graph file (Turtle, N-Triples, RDF/XML, JSON-LD, ..., or SHACLC as
    /// `.shaclc` or `.shc`; `.gz` allowed)
    #[arg(long, required = true)]
    shapes: Option<PathBuf>,
    /// Data graph: `default`, `union` (all graphs) or a graph IRI
    #[arg(long, default_value = "default")]
    graph: String,
    /// Report format: ttl, json, text (also nt, jsonld, rdfxml)
    #[arg(long, default_value = "ttl")]
    format: String,
    /// Leave materialized inferences (`urn:x-sparkles:inferred`) out of the data graph
    #[arg(long)]
    no_inferences: bool,
    /// Timeout in seconds
    #[arg(long)]
    timeout: Option<f64>,
}

#[cfg(test)]
mod shacl_cli_tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn legacy_and_explicit_shacl_parsing() {
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(|| {
                let legacy = Cli::try_parse_from([
                    "sparkles",
                    "shacl",
                    "--log-format",
                    "json",
                    "--shapes",
                    "validate",
                    "--loc",
                    "validate",
                    "--data",
                    "parse",
                ])
                .unwrap();
                assert!(matches!(legacy.log_format, LogFormat::Json));
                let Cmd::Shacl { cmd: None, args } = legacy.cmd else {
                    panic!("expected legacy validation");
                };
                assert_eq!(args.shapes, Some(PathBuf::from("validate")));
                assert_eq!(args.loc, Some(PathBuf::from("validate")));
                assert_eq!(args.data, [PathBuf::from("parse")]);
                assert_eq!(args.format, "ttl");
                assert_eq!(args.graph, "default");

                let explicit = Cli::try_parse_from([
                    "sparkles",
                    "--no-validate",
                    "shacl",
                    "validate",
                    "--shapes",
                    "validate",
                    "--data",
                    "parse",
                    "--data",
                    "validate",
                    "--log-format",
                    "json",
                ])
                .unwrap();
                assert!(explicit.no_validate);
                assert!(matches!(explicit.log_format, LogFormat::Json));
                let Cmd::Shacl {
                    cmd: Some(ShaclCmd::Validate(args)),
                    ..
                } = explicit.cmd
                else {
                    panic!("expected explicit validation");
                };
                assert_eq!(args.shapes, Some(PathBuf::from("validate")));
                assert_eq!(
                    args.data,
                    [PathBuf::from("parse"), PathBuf::from("validate")]
                );
                assert_eq!(args.format, "ttl");

                for command in ["parse", "p", "print"] {
                    let cli =
                        Cli::try_parse_from(["sparkles", "shacl", command, "validate"]).unwrap();
                    let Cmd::Shacl {
                        cmd: Some(ShaclCmd::Parse { files, .. }),
                        ..
                    } = cli.cmd
                    else {
                        panic!("expected shapes conversion");
                    };
                    assert_eq!(files, [PathBuf::from("validate")]);
                }

                for args in [&["shacl"][..], &["shacl", "validate"][..]] {
                    match Cli::try_parse_from(
                        std::iter::once("sparkles").chain(args.iter().copied()),
                    ) {
                        Err(error) => assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument),
                        Ok(_) => panic!("unexpectedly accepted {args:?}"),
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

#[derive(Subcommand)]
enum SnapshotCmd {
    /// Pin a commit under a name (default: the head)
    Create {
        #[arg(long)]
        loc: PathBuf,
        name: String,
        /// N, commit:N, time:<RFC 3339>, snapshot:NAME
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        note: Option<String>,
        /// Remove the pin after this duration (90s, 30m, 12h, 7d, 2w) or at this RFC 3339
        /// time (a running server's history upkeep, or the next `snapshot gc`)
        #[arg(long)]
        expires: Option<String>,
        /// keep the pinned state materialized in a server's history cache
        #[arg(long)]
        warm: bool,
    },
    /// List named snapshots
    List {
        #[arg(long)]
        loc: PathBuf,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// Remove a named snapshot (and the history only it kept)
    Delete {
        #[arg(long)]
        loc: PathBuf,
        name: String,
    },
    /// Retained generations and readable commits
    History {
        #[arg(long)]
        loc: PathBuf,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// Keep the recent past readable: the last N commits and/or a duration (90s, 30m, 12h, 7d)
    Retain {
        #[arg(long)]
        loc: PathBuf,
        #[arg(long)]
        keep_commits: Option<u64>,
        #[arg(long)]
        keep_age: Option<String>,
        /// At most this much disk for generations only the window keeps (512MiB, 10GiB)
        #[arg(long)]
        max_bytes: Option<String>,
        /// turn retention off
        #[arg(long, conflicts_with_all = ["keep_commits", "keep_age", "max_bytes"])]
        off: bool,
    },
    /// Pin the head on a schedule as PREFIX<UTC time> and keep the newest few; without
    /// --every, list the schedules (or remove one with --remove)
    Schedule {
        #[arg(long)]
        loc: PathBuf,
        /// the names' prefix, such as daily-
        #[arg(long, required_unless_present = "remove", conflicts_with = "remove")]
        prefix: Option<String>,
        /// how often (30m, 12h, 1d, 1w)
        #[arg(long, requires = "prefix")]
        every: Option<String>,
        /// how many of the schedule's snapshots to keep
        #[arg(long, default_value_t = 7)]
        keep_last: u32,
        /// remove the schedule with this prefix (its snapshots stay)
        #[arg(long)]
        remove: Option<String>,
    },
    /// Drop expired pins, make the pins schedules call for, collect the history nothing
    /// keeps any more and prune the commit catalog (a running server does this every
    /// minute)
    Gc {
        #[arg(long)]
        loc: PathBuf,
    },
    /// Prune the metadata of commits that can no longer be read: keep the last N
    /// commits and/or those of a duration (90s, 30m, 12h, 7d), beyond the readable ones
    Catalog {
        #[arg(long)]
        loc: PathBuf,
        #[arg(long)]
        keep_commits: Option<u64>,
        #[arg(long)]
        keep_age: Option<String>,
        /// keep every commit's metadata (the default)
        #[arg(long, conflicts_with_all = ["keep_commits", "keep_age"])]
        off: bool,
    },
}

fn snapshot_cmd(cmd: SnapshotCmd, opts: StoreOptions) -> Result<()> {
    use sparkles::history::{At, Retention};
    match cmd {
        SnapshotCmd::Create {
            loc,
            name,
            at,
            note,
            expires,
            warm,
        } => {
            let store = branch_cmd::open_db(&loc, opts)?;
            let at: At = at.as_deref().unwrap_or("head").parse()?;
            let expires = match expires {
                None => None,
                Some(e) => Some(match format!("time:{e}").parse::<At>() {
                    Ok(At::Time(ms)) => ms,
                    _ => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)?
                            .as_millis() as i64;
                        now + parse_duration_ms(&e)? as i64
                    }
                }),
            };
            let (s, created) = store.create_snapshot_opts(
                &name,
                &at,
                &sparkles::history::SnapshotOptions {
                    note,
                    expires_ms: expires,
                    warm,
                },
            )?;
            println!(
                "{} → commit {}{}",
                s.name,
                s.seq,
                if created { "" } else { " (already pinned)" }
            );
        }
        SnapshotCmd::List { loc, format } => {
            let store = branch_cmd::open_db(&loc, opts)?;
            let snaps = store.snapshots();
            if format == "json" {
                let j: Vec<serde_json::Value> = snaps
                    .iter()
                    .map(|s| {
                        serde_json::json!({
                            "name": s.name, "seq": s.seq, "commit": s.commit,
                            "created": sparkles::commit::rfc3339_ms(s.created_ms),
                            "note": s.note, "generation": s.generation,
                            "reconstructable": s.reconstructable,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&j)?);
            } else {
                println!(
                    "{:<16} {:>8}  {:<24}  {:<10}  note",
                    "snapshot", "commit", "timestamp", "generation"
                );
                for s in snaps {
                    println!(
                        "{:<16} {:>8}  {:<24}  {:<10}  {}{}",
                        s.name,
                        s.seq,
                        s.commit.map(|c| c.timestamp()).unwrap_or_default(),
                        s.generation.unwrap_or_else(|| "-".into()),
                        s.note.unwrap_or_default(),
                        if s.reconstructable {
                            ""
                        } else {
                            "  (not reconstructable)"
                        }
                    );
                }
            }
        }
        SnapshotCmd::Delete { loc, name } => {
            let store = branch_cmd::open_db(&loc, opts)?;
            if !store.delete_snapshot(&name)? {
                bail!("no snapshot '{name}'");
            }
            println!("deleted {name}");
        }
        SnapshotCmd::History { loc, format } => {
            let store = branch_cmd::open_db(&loc, opts)?;
            print_history(&store.history(), &format)?;
        }
        SnapshotCmd::Retain {
            loc,
            keep_commits,
            keep_age,
            max_bytes,
            off,
        } => {
            let store = branch_cmd::open_db(&loc, opts)?;
            let r = if off {
                Retention::default()
            } else {
                Retention {
                    keep_commits,
                    keep_age_ms: keep_age.as_deref().map(parse_duration_ms).transpose()?,
                    max_bytes: max_bytes
                        .map(|b| {
                            http::history::parse_size(&serde_json::Value::String(b.clone()))
                                .with_context(|| format!("invalid size {b:?}: use 512MiB, 10GiB"))
                        })
                        .transpose()?,
                }
            };
            print_history(&store.set_retention(r)?, "text")?;
        }
        SnapshotCmd::Schedule {
            loc,
            prefix,
            every,
            keep_last,
            remove,
        } => {
            let store = branch_cmd::open_db(&loc, opts)?;
            let mut all = store.schedules();
            if let Some(p) = remove {
                let before = all.len();
                all.retain(|s| s.prefix != p);
                if all.len() == before {
                    bail!("no schedule with the prefix {p:?}");
                }
                store.set_schedules(all.clone())?;
            } else if let (Some(prefix), Some(every)) = (prefix, every) {
                all.retain(|s| s.prefix != prefix);
                all.push(sparkles::history::Schedule {
                    prefix,
                    every_ms: parse_duration_ms(&every)?,
                    keep_last,
                });
                store.set_schedules(all.clone())?;
            }
            for s in &all {
                println!(
                    "{}<time>  every {}s  keep {}",
                    s.prefix,
                    s.every_ms / 1000,
                    s.keep_last
                );
            }
        }
        SnapshotCmd::Gc { loc } => {
            let store = branch_cmd::open_db(&loc, opts)?;
            let t = store.history_tick()?;
            for n in &t.created {
                println!("created {n}");
            }
            for n in t.expired.iter().chain(&t.rotated) {
                println!("removed {n}");
            }
            let pruned = t.pruned + store.prune_commits()?;
            if pruned > 0 {
                println!("pruned {pruned} commit records");
            }
            print_history(&store.history(), "text")?;
        }
        SnapshotCmd::Catalog {
            loc,
            keep_commits,
            keep_age,
            off,
        } => {
            let store = branch_cmd::open_db(&loc, opts)?;
            let c = if off {
                sparkles::history::CatalogHorizon::default()
            } else {
                sparkles::history::CatalogHorizon {
                    keep_commits,
                    keep_age_ms: keep_age.as_deref().map(parse_duration_ms).transpose()?,
                }
            };
            print_history(&store.set_catalog_horizon(c)?, "text")?;
        }
    }
    Ok(())
}

/// The arguments of `sparkles history`.
struct HistoryArgs {
    subject: Vec<String>,
    predicate: Vec<String>,
    object: Vec<String>,
    graph: Vec<String>,
    from: Option<String>,
    to: Option<String>,
    op: Option<String>,
    limit: usize,
    desc: bool,
    format: String,
}

/// A term argument: N-Triples syntax, or a bare IRI.
fn term_arg(v: &str) -> Result<oxrdf::Term> {
    let v = v.trim();
    if v.starts_with('<') || v.starts_with('"') || v.starts_with("_:") {
        v.parse::<oxrdf::Term>()
            .map_err(|e| anyhow::anyhow!("invalid term {v:?}: {e}"))
    } else {
        Ok(oxrdf::Term::NamedNode(
            oxrdf::NamedNode::new(v).with_context(|| format!("invalid IRI {v:?}"))?,
        ))
    }
}

fn history_cmd(loc: &std::path::Path, a: HistoryArgs, opts: StoreOptions) -> Result<()> {
    use sparkles::store::{DiffOp, HistoryBound, HistoryQuery};
    if !matches!(a.format.as_str(), "text" | "json") {
        bail!("unknown format {:?}: use text or json", a.format);
    }
    let store = Store::open(loc, opts)?;
    let terms = |v: &[String]| v.iter().map(|t| term_arg(t)).collect::<Result<Vec<_>>>();
    let predicates = terms(&a.predicate)?
        .into_iter()
        .map(|t| match t {
            oxrdf::Term::NamedNode(n) => Ok(n),
            t => bail!("--predicate {t} is not an IRI"),
        })
        .collect::<Result<Vec<_>>>()?;
    let graphs = a
        .graph
        .iter()
        .map(|g| match g.as_str() {
            "default" => Ok(oxrdf::GraphName::DefaultGraph),
            g => Ok(oxrdf::GraphName::NamedNode(
                oxrdf::NamedNode::new(g).with_context(|| format!("invalid graph IRI {g:?}"))?,
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    let bound = |s: &Option<String>| -> Result<Option<HistoryBound>> {
        Ok(match s {
            Some(s) => Some(HistoryBound::At(s.parse()?)),
            None => None,
        })
    };
    let q = HistoryQuery {
        subjects: terms(&a.subject)?,
        predicates,
        objects: terms(&a.object)?,
        graphs,
        from: bound(&a.from)?,
        to: bound(&a.to)?,
        op: match a.op.as_deref() {
            None => None,
            Some("add") => Some(DiffOp::Add),
            Some("remove") => Some(DiffOp::Remove),
            Some(o) => bail!("--op must be add or remove, not {o:?}"),
        },
        limit: a.limit,
        descending: a.desc,
        ..Default::default()
    };
    let t = Instant::now();
    let r = store.history_changes(&q)?;
    eprintln!(
        "commits {}..{}: {} change(s){} ({:.1} ms)",
        r.from,
        r.to,
        r.changes.len(),
        if r.truncated {
            ", more past --limit"
        } else {
            ""
        },
        t.elapsed().as_secs_f64() * 1000.0
    );
    for u in &r.unrecorded {
        eprintln!(
            "commits {}..{} are not recorded ({})",
            u.from,
            u.to,
            serde_json::to_value(u.reason)?.as_str().unwrap_or("")
        );
    }
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for c in &r.changes {
        if a.format == "json" {
            let j = serde_json::json!({
                "commit": c.commit.seq,
                "timestamp": c.commit.timestamp(),
                "kind": c.commit.kind.name(),
                "author": c.commit.author.as_deref(),
                "message": c.commit.message.as_deref(),
                "op": match c.op { DiffOp::Add => "add", DiffOp::Remove => "remove" },
                "quad": sparkles::annotations::nquads_line(&c.quad),
            });
            writeln!(out, "{j}")?;
        } else {
            let who = match (&c.commit.author, &c.commit.message) {
                (Some(a), Some(m)) => format!("  # {a}: {m}"),
                (Some(a), None) => format!("  # {a}"),
                (None, Some(m)) => format!("  # {m}"),
                (None, None) => String::new(),
            };
            writeln!(
                out,
                "{:>8}  {}  {} {}{who}",
                c.commit.seq,
                c.commit.timestamp(),
                c.op.sign(),
                sparkles::annotations::nquads_line(&c.quad)
            )?;
        }
    }
    Ok(())
}

fn diff_cmd(
    loc: &std::path::Path,
    from: &str,
    to: &str,
    graph: Option<&str>,
    format: &str,
    opts: StoreOptions,
) -> Result<()> {
    use sparkles::store::{DiffOp, DiffOptions};
    if !matches!(format, "diff" | "json" | "count" | "patch" | "patch-binary") {
        bail!("unknown format {format:?}: use diff, json, count, patch or patch-binary");
    }
    let store = branch_cmd::open_db(loc, opts)?;
    let graph = match graph {
        None => None,
        Some("default") => Some(oxrdf::GraphName::DefaultGraph),
        Some(g) => Some(oxrdf::GraphName::NamedNode(
            oxrdf::NamedNode::new(g).with_context(|| format!("invalid graph IRI {g:?}"))?,
        )),
    };
    let t = Instant::now();
    let d = store.diff(
        &from.parse()?,
        &to.parse()?,
        &DiffOptions {
            graph,
            ..Default::default()
        },
    )?;
    eprintln!(
        "commit {} → commit {}: +{} −{} ({}, {:.1} ms)",
        d.from.commit.seq,
        d.to.commit.seq,
        d.added,
        d.removed,
        d.method.as_str(),
        t.elapsed().as_secs_f64() * 1000.0
    );
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    match format {
        "count" => writeln!(out, "+{} -{}", d.added, d.removed)?,
        "json" => {
            let quads: Vec<serde_json::Value> = d
                .iter()
                .map(|(op, q)| {
                    serde_json::json!({
                        "op": op.sign().to_string(),
                        "subject": q.subject.to_string(),
                        "predicate": q.predicate.to_string(),
                        "object": q.object.to_string(),
                        "graph": match &q.graph_name {
                            oxrdf::GraphName::DefaultGraph => serde_json::Value::Null,
                            g => g.to_string().into(),
                        },
                    })
                })
                .collect();
            let j = serde_json::json!({
                "from": { "selector": d.from.at.to_string(), "commit": d.from.commit },
                "to": { "selector": d.to.at.to_string(), "commit": d.to.commit },
                "added": d.added,
                "removed": d.removed,
                "method": d.method.as_str(),
                "quads": quads,
            });
            serde_json::to_writer_pretty(&mut out, &j)?;
            writeln!(out)?;
        }
        "patch" | "patch-binary" => {
            use sparkles::patch::{PatchWriter, commit_iri, write_patch};
            let id = store.dataset_id();
            let quads: Vec<(DiffOp, oxrdf::Quad)> = d.iter().collect();
            let mut w = PatchWriter::new(&mut out, format == "patch-binary");
            write_patch(
                &mut w,
                &commit_iri(id, d.to.commit.seq),
                Some(&commit_iri(id, d.from.commit.seq)),
                quads.iter().map(|(op, q)| (*op, q)),
            )?;
        }
        _ => {
            for (op, q) in d.iter() {
                let sign = if op == DiffOp::Add { '+' } else { '-' };
                writeln!(out, "{sign} {}", sparkles::annotations::nquads_line(&q))?;
            }
        }
    }
    out.flush()?;
    Ok(())
}

fn print_history(h: &sparkles::history::HistoryStatus, format: &str) -> Result<()> {
    if format == "json" {
        let j = serde_json::json!({
            "head": h.head,
            "reconstructable": h.reconstructable.iter().map(|(a, b)| serde_json::json!({"from": a, "to": b})).collect::<Vec<_>>(),
            "bytes": h.bytes,
            "generations": h.generations.iter().map(|g| serde_json::json!({
                "name": g.name, "baseSeq": g.base_seq, "endSeq": g.end_seq, "bytes": g.bytes,
                "current": g.current, "heldBy": g.held_by.iter().map(|x| x.to_string()).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "retention": h.retention,
            "catalog": h.catalog,
            "firstRetained": h.first_commit,
            "snapshots": h.snapshots,
        });
        println!("{}", serde_json::to_string_pretty(&j)?);
        return Ok(());
    }
    let ranges: Vec<String> = h
        .reconstructable
        .iter()
        .map(|(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}..{b}")
            }
        })
        .collect();
    println!("head {}   readable commits: {}", h.head, ranges.join(", "));
    for g in &h.generations {
        let held: Vec<String> = g.held_by.iter().map(|x| x.to_string()).collect();
        println!(
            "  {}  commits {}..{}  {}  {}",
            g.name,
            g.base_seq,
            g.end_seq,
            if g.current {
                "current".to_string()
            } else {
                format!("{} MiB", g.bytes >> 20)
            },
            held.join(", ")
        );
    }
    let r = &h.retention;
    println!(
        "retention: {}",
        match (r.keep_commits, r.keep_age_ms) {
            (None, None) => "off".to_string(),
            (c, a) => format!(
                "{}{}{}",
                c.map(|c| format!("last {c} commits ")).unwrap_or_default(),
                a.map(|a| format!("last {}s ", a / 1000))
                    .unwrap_or_default(),
                r.max_bytes
                    .map(|b| format!("at most {} MiB", b >> 20))
                    .unwrap_or_default()
            )
            .trim_end()
            .to_string(),
        }
    );
    let c = &h.catalog;
    println!(
        "commit catalog: from commit {}, {}",
        h.first_commit,
        match (c.keep_commits, c.keep_age_ms) {
            (None, None) => "keeps every commit".to_string(),
            (n, a) => format!(
                "keeps the readable commits{}{}",
                n.map(|n| format!(" and the last {n}")).unwrap_or_default(),
                a.map(|a| format!(" and those of the last {}s", a / 1000))
                    .unwrap_or_default()
            ),
        }
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum LogFormat {
    Text,
    Json,
}

/// Where request threads run on a processor with performance and efficiency cores
/// (`serve --request-cpus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum RequestCpus {
    /// On a hybrid processor, request work runs on the performance cores while at most
    /// one request per performance core is in flight, and the query pool leaves a CPU
    /// free for every four efficiency cores. Elsewhere, as `all`.
    Auto,
    /// Every thread may run on every CPU, and the query pool has a thread per logical CPU.
    All,
}

/// Compression of a dump or backup.
#[derive(clap::Args, Clone, Debug)]
struct CompressArgs {
    /// none, gzip, xz, bzip2, zstd, brotli or lz4 (default: from the file extension, or the
    /// command's default)
    #[arg(long)]
    compress: Option<String>,
    /// Level of the codec: gzip 0-9, zstd 1-22, brotli 0-11
    #[arg(long)]
    level: Option<i32>,
    /// zstd worker threads (default: up to 8)
    #[arg(long)]
    threads: Option<usize>,
}

impl CompressArgs {
    fn codec(&self, default: sparkles::codec::Codec) -> Result<sparkles::codec::Codec> {
        let c = match &self.compress {
            Some(c) => sparkles::codec::Codec::parse(c)?,
            None => default,
        };
        if !c.supported() {
            bail!("built without {c}");
        }
        Ok(c)
    }
    fn level(&self) -> Option<sparkles::codec::Level> {
        self.level.map(sparkles::codec::Level)
    }
    fn threads(&self) -> usize {
        self.threads.unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(8)
        })
    }
}

// parsed once; `serve` has most of the flags
/// Whether streamed operators may spill to disk (`serve --spill`), and whether their
/// files are encrypted with keys held only in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum SpillMode {
    On,
    Off,
    Encrypted,
}

/// The disk all queries' spill files may reserve when `--spill-max-mb` is not given: a
/// quarter of the free space where the spill directory goes, at most 64 GiB, or 16 GiB
/// when that cannot be measured. The directory may not exist yet, so the nearest
/// existing directory above it is measured, a relative path counting from the working
/// directory.
fn default_spill_capacity(dir: &std::path::Path) -> u64 {
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let measured = dir.ancestors().find(|d| d.is_dir()).unwrap_or(&dir);
    sparkles::disk::free_bytes(measured).map_or(16 << 30, |free| (free / 4).min(64 << 30))
}

/// Open the spill directory for `serve --spill on`, removing what dead processes left in
/// it. A directory that cannot be used is an error, as is one on a file system that keeps
/// its files in memory, where spilled state would take the memory that spill is meant to
/// save. The caller fails the start when spill was asked for explicitly and runs without
/// spill otherwise. A directory on a network file system is used with a warning, since
/// its locks may not reach other machines.
fn open_spill(
    dir: &std::path::Path,
    max_mb: Option<u64>,
    query_mb: u64,
    min_free_mb: u64,
    encrypted: bool,
) -> anyhow::Result<Arc<sparkles::spill::Spill>> {
    let mib = |flag: &str, mb: u64| {
        mb.checked_mul(1 << 20)
            .ok_or_else(|| anyhow::anyhow!("--{flag} {mb} is too large"))
    };
    let max_bytes = match max_mb {
        Some(0) => bail!("--spill-max-mb must be positive; use --spill off to turn spill off"),
        Some(mb) => mib("spill-max-mb", mb)?,
        None => default_spill_capacity(dir),
    };
    let options = sparkles::spill::SpillOptions {
        dir: dir.to_path_buf(),
        max_bytes,
        query_bytes: if query_mb == 0 {
            max_bytes
        } else {
            mib("query-spill-mb", query_mb)?
        },
        min_free_bytes: mib("min-free-disk-mb", min_free_mb)?,
        encrypted,
    };
    let spill =
        sparkles::spill::Spill::open(&options).map_err(|e| anyhow::anyhow!("--spill: {e}"))?;
    match sparkles::disk::special_file_system(spill.dir()) {
        Ok(Some(fs)) if sparkles::disk::in_memory_file_system(fs) => bail!(
            "--spill: the spill directory {} is on {fs}, which keeps its files in \
             memory; give --spill-dir a directory on a disk",
            dir.display()
        ),
        Ok(Some(fs)) => tracing::warn!(target: "sparkles",
            "the spill directory {} is on {fs}; spill files belong on a local disk",
            dir.display()
        ),
        Ok(None) => {}
        Err(e) => tracing::warn!(target: "sparkles",
            "could not tell the file system of the spill directory {}: {e}",
            dir.display()
        ),
    }
    tracing::info!(target: "sparkles",
        "spill directory {}, {} MiB for all queries{}",
        spill.dir().display(),
        max_bytes >> 20,
        if encrypted { ", encrypted" } else { "" }
    );
    Ok(spill)
}

#[derive(Subcommand)]
enum InferCmd {
    /// Materialize inferences, optionally checking for inconsistencies afterward
    Run(InferRunArgs),
}

#[derive(clap::Args)]
struct InferArgs {
    #[command(flatten)]
    run: InferRunArgs,
    /// Remove materialized inferences instead
    #[arg(long, conflicts_with_all = ["full", "check"])]
    clear: bool,
    /// Print the reasoning status (are the inferences up to date?)
    #[arg(long, conflicts_with_all = ["clear", "check", "profile", "rules"])]
    status: bool,
    /// Compare entailments of two states, such as main..feature, without writing
    #[arg(long, value_name = "FROM..TO", conflicts_with_all = ["clear", "full", "status", "check", "why", "why_not"])]
    diff: Option<String>,
    /// Set the dataset's query-time reasoning default (spec F17 §2.2): auto, demand,
    /// materialized or false. Alone, it materializes nothing
    #[arg(long, value_name = "MODE", conflicts_with_all = ["clear", "status", "diff"])]
    query_default: Option<String>,
    /// With --query-default: record --profile or --rules and the input graph options
    /// as the dataset's query-time reasoning and materialize nothing, as a Jena rule
    /// set in backward mode answers every query on demand (spec F17 §5.3)
    #[arg(long, requires = "query_default", conflicts_with = "check")]
    query_only: bool,
    /// Explain why the database entails a triple, given in Turtle with the
    /// database's prefixes, such as '<http://ex.org/tom> a ex:Animal'
    #[arg(long, value_name = "TRIPLE", conflicts_with_all = ["clear", "check", "status", "rules", "full", "why_not"])]
    why: Option<String>,
    /// Explain which missing facts would entail a triple
    #[arg(long, value_name = "TRIPLE", conflicts_with_all = ["clear", "check", "status", "rules", "full", "why"])]
    why_not: Option<String>,
    /// Missing facts per hypothesis, at most four
    #[arg(long, default_value_t = 2)]
    max_missing: usize,
    /// Hypotheses returned by a why-not search
    #[arg(long, default_value_t = 10)]
    max_hypotheses: usize,
    /// Read materialized inferences or derive on demand
    #[arg(long, value_parser = ["materialized", "demand"])]
    source: Option<String>,
    /// Derivations whose top rules differ, with --why (at most 10)
    #[arg(long, value_name = "N", default_value_t = 1)]
    max_trees: usize,
    /// The depth of the trees, with --why (at most 64); deeper nodes are cut
    #[arg(long, value_name = "N", default_value_t = 32)]
    max_depth: u32,
}

#[derive(clap::Args)]
struct InferRunArgs {
    #[arg(long, required = true)]
    loc: Option<PathBuf>,
    /// rdfs (the default), rdfs-simple or owl-rl
    #[arg(long)]
    profile: Option<String>,
    #[arg(long)]
    rules: Option<PathBuf>,
    /// Add a built-in vocabulary's axioms to the rules: geosparql (repeatable)
    #[arg(long = "vocab", value_name = "NAME")]
    vocab: Vec<String>,
    /// Also materialize geo:hasDefaultGeometry for features with exactly one
    /// geo:hasGeometry
    #[arg(long)]
    geo_default_geometry: bool,
    /// Materialize in full instead of updating the previous materialization
    /// incrementally
    #[arg(long)]
    full: bool,
    /// Run the inconsistency checks. With infer run, check after materializing.
    /// Exits with 1 when violations are found, 2 when incomplete
    #[arg(long)]
    check: bool,
    /// Include the first minimal asserted support of each diagnostics finding
    #[arg(long, requires = "check")]
    justify: bool,
    /// Oracle checks shared by all justification searches
    #[arg(long, default_value_t = 500)]
    max_checks: usize,
    /// Comma-separated check ids (default: all)
    #[arg(long, value_delimiter = ',', requires = "check")]
    checks: Vec<String>,
    /// Findings per check
    #[arg(long, default_value_t = 100, requires = "check")]
    limit: usize,
    /// Check the asserted data only, without the materialized inferences
    #[arg(long, requires = "check")]
    no_inferences: bool,
    /// Check the merge of these graphs instead of the default graph: `default` or a
    /// graph IRI (repeatable). The inferences are included only with `default`
    #[arg(long = "graph", value_name = "GRAPH", requires = "check")]
    graphs: Vec<String>,
    /// `subclass` (type tests follow rdfs:subClassOf*) or `none`
    #[arg(long, default_value = "subclass", requires = "check")]
    closure: String,
    /// text or json (with --check also turtle)
    #[arg(long, default_value = "text")]
    format: String,
    /// Timeout in seconds for diagnostics or explanations
    #[arg(long)]
    timeout: Option<f64>,
    /// A graph whose triples the rules read: `default` or a graph IRI (repeatable;
    /// default: the default graph). Without input options, a run reads the graphs
    /// the recorded status names
    #[arg(long = "data-graph", value_name = "GRAPH")]
    data_graphs: Vec<String>,
    /// A graph that holds the ontology, read like the data graphs (repeatable)
    #[arg(long = "ontology-graph", value_name = "GRAPH")]
    ontology_graphs: Vec<String>,
    /// What to do with owl:imports: `none`, `dataset` (follow them to graphs of the
    /// database, the default) or `fetch` (also load the missing ones, as LOAD does)
    #[arg(long, value_name = "MODE")]
    imports: Option<String>,
    /// A Jena location-mapping file (lm:name/lm:altName, lm:prefix/lm:altPrefix) for
    /// the imports
    #[arg(long, value_name = "FILE")]
    location_mapping: Option<PathBuf>,
    /// Load again the imports that earlier runs fetched
    #[arg(long)]
    refresh_imports: bool,
    /// Threads that the run evaluates rules on (default: all cores)
    #[arg(long, value_name = "N")]
    threads: Option<usize>,
    /// The derived triples the run may produce before it fails (0: no limit)
    #[arg(long, value_name = "N", default_value_t = state::DEFAULT_REASON_MAX_INFERRED)]
    max_inferred: usize,
    // where fetched imports may come from
    #[command(flatten)]
    outbound: outbound::OutboundArgs,
}

#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Cmd {
    /// Run the SPARQL server with the web UI
    Serve {
        /// Directory holding the dataset registry, databases and backups
        #[arg(long, default_value = "./data", help_heading = "Datasets and storage")]
        data: PathBuf,
        /// Address to listen on; a non-loopback address needs --auth-config or
        /// --allow-open-network
        #[arg(long, default_value = "127.0.0.1", help_heading = "Network and HTTP")]
        host: String,
        #[arg(long, default_value_t = 3030, help_heading = "Network and HTTP")]
        port: u16,
        /// Add an in-memory dataset (not persisted), e.g. --mem ds
        #[arg(long, help_heading = "Datasets and storage")]
        mem: Vec<String>,
        /// Start from a Fuseki configuration: a config.ttl, or a Fuseki base directory
        /// with config.ttl, configuration/ and shiro.ini. Its datasets, indexes,
        /// inference, timeouts and access rules are converted at each start, and the
        /// flags given here win; a part with no Sparkles equivalent stops the start
        #[arg(long, value_name = "PATH", help_heading = "Datasets and storage")]
        fuseki_config: Option<PathBuf>,
        /// Serve an existing database directory, e.g. --loc ds=/path/to/db
        #[arg(long, help_heading = "Datasets and storage")]
        loc: Vec<String>,
        /// The directory of the dictionaries of the ja-dict, zh-dict and ko-dict
        /// full-text analyzers, which `sparkles text-dict` installs [default:
        /// DATA/text-dicts]
        #[arg(
            long,
            value_name = "DIR",
            env = "SPARKLES_TEXT_DICTS",
            help_heading = "Search, reasoning, and validation"
        )]
        text_dicts: Option<PathBuf>,
        /// Default query timeout in seconds [default: 60]
        #[arg(
            long,
            value_name = "TIMEOUT",
            help_heading = "Queries and request limits"
        )]
        timeout: Option<f64>,
        /// Largest `timeout` a query or update may ask for, in seconds (0: unlimited);
        /// never below --timeout or --update-timeout
        #[arg(
            long,
            default_value_t = 1800.0,
            help_heading = "Queries and request limits"
        )]
        max_timeout: f64,
        /// How a query runs when its request names no `execution`: `auto` streams the
        /// plans that measured faster and runs the rest eagerly, `eager` runs every query
        /// eagerly
        #[arg(long, value_name = "MODE", default_value = "auto", value_parser = ["auto", "eager"], help_heading = "Queries and request limits")]
        default_execution: String,
        /// Reject updates, uploads and admin changes
        #[arg(long, help_heading = "Authentication and access")]
        read_only: bool,
        /// Disable federated SERVICE calls
        #[arg(long, help_heading = "Queries and request limits")]
        no_service: bool,
        #[command(flatten, next_help_heading = "Queries and request limits")]
        outbound: outbound::OutboundArgs,
        #[command(flatten, next_help_heading = "Optional services and models")]
        models: models::ModelArgs,
        #[command(flatten, next_help_heading = "Optional services and models")]
        model_store: model_store::ModelStoreArgs,
        /// Declared dataset settings, as JSON (spec C19 §5): defaults and per-dataset
        /// values of the assistant, memory and ingest settings, and the fields that cannot
        /// be changed at runtime, including server.locked for the model configuration and
        /// its secrets. Read again on SIGHUP, together with --model-config
        #[arg(long, value_name = "FILE", help_heading = "Datasets and storage")]
        settings: Option<PathBuf>,
        /// Seal the runtime secret values of `/$/server/secrets` in the data directory
        /// with this key, read once at the start: file:PATH, env:VAR, credential:NAME
        /// (in $CREDENTIALS_DIRECTORY) or command:CMD. The key is 32 bytes as 64
        /// hexadecimal digits or base64. Without it the server uses the credential
        /// sparkles-secrets-key, then <data>/secrets.key, which it generates when it
        /// first stores a value. Plaintext values are sealed at the start. `none` keeps
        /// the values as plaintext files
        #[arg(
            long,
            value_name = "SOURCE",
            env = "SPARKLES_SECRETS_KEY",
            help_heading = "Authentication and access"
        )]
        secrets_key: Option<String>,
        #[cfg(feature = "mcp")]
        #[command(flatten, next_help_heading = "Optional services and models")]
        ingest: ingest::IngestServeArgs,
        /// How many days each principal's ask history is kept, for datasets whose
        /// assistant settings do not say (0: no history; spec C18 §6.4)
        #[arg(long, value_name = "DAYS", default_value_t = assistant::DEFAULT_HISTORY_DAYS, help_heading = "Optional services and models")]
        ask_history_days: u32,
        /// A secret vector indexes may name as their embedding API key, read from an
        /// environment variable or a file when a request is made: NAME=env:VARIABLE or
        /// NAME=file:PATH (repeatable)
        #[arg(
            long,
            value_name = "NAME=SOURCE",
            help_heading = "Optional services and models"
        )]
        embedding_secret: Vec<String>,
        /// Compute no embeddings: no worker sends text to a provider, and searches
        /// cannot pass text (the configurations are kept)
        #[arg(long, help_heading = "Optional services and models")]
        no_embedding: bool,
        /// Let `LOAD <file:…>` read the files under this directory (and nothing else);
        /// without it, the server refuses file loads
        #[arg(long, value_name = "DIR", help_heading = "Datasets and storage")]
        load_dir: Option<PathBuf>,
        /// Let datasets sync from the Git repositories under this directory (and nothing
        /// else); without it, the server refuses Git sync remotes
        #[arg(long, value_name = "DIR", help_heading = "Datasets and storage")]
        git_sync_root: Option<PathBuf>,
        /// Return free heap memory to the OS after this many idle milliseconds (0: never)
        #[arg(long, default_value_t = 1000, help_heading = "Datasets and storage")]
        idle_release_ms: u64,
        /// Do not run the query that builds the query path's one-time state before the
        /// server reports ready
        #[arg(long, help_heading = "Datasets and storage")]
        no_warm_up: bool,
        /// Do not map the executable's code into memory at start, which keeps about 100 MB
        /// of shared file pages out of the resident set
        #[arg(long, help_heading = "Datasets and storage")]
        no_code_prefault: bool,
        /// Record the index blocks and file pages that each persistent dataset used, at
        /// shutdown and every --prewarm-interval seconds, and after a start is ready read
        /// the ones recorded before in the background (off by default)
        #[arg(long, help_heading = "Datasets and storage")]
        prewarm: bool,
        /// Seconds between two recordings of the prewarm lists (with --prewarm)
        #[arg(
            long,
            value_name = "SECONDS",
            default_value_t = 300.0,
            help_heading = "Datasets and storage"
        )]
        prewarm_interval: f64,
        /// Enable full-text search for a dataset: NAME, or NAME=CONFIG.json
        #[arg(long, help_heading = "Search, reasoning, and validation")]
        text: Vec<String>,
        /// Enable the spatial index (GeoSPARQL) for a dataset: NAME, or NAME=geo.json
        #[arg(long, help_heading = "Search, reasoning, and validation")]
        geo: Vec<String>,
        /// Set a dataset's write-time validation at startup from NAME=CONFIG.json (the
        /// body of PUT /$/validation/{ds}), or with NAME alone validate it with the
        /// configuration it has; the data is validated in full and the result logged
        #[arg(
            long,
            value_name = "NAME[=CONFIG]",
            help_heading = "Search, reasoning, and validation"
        )]
        validate: Vec<String>,
        /// Answer a dataset's queries over the RDFS closure of its graphs with respect to
        /// the schema in FILE, as Fuseki's --rdfs does (NAME=FILE, repeatable); the
        /// setting is kept like one made with PUT /$/rdfs/{ds}
        #[arg(
            long,
            value_name = "NAME=FILE",
            help_heading = "Search, reasoning, and validation"
        )]
        rdfs: Vec<String>,
        /// Set a dataset's query-time reasoning profile at startup (NAME=PROFILE,
        /// repeatable; spec F17 §2.2): rdfs, rdfs-simple, owl-rl or a Jena rules file as
        /// rules:FILE. The setting is kept like one made with PUT /$/reason/{ds}/query,
        /// and a setting the dataset already has keeps its other members
        #[arg(
            long,
            value_name = "NAME=PROFILE",
            help_heading = "Search, reasoning, and validation"
        )]
        query_reasoning: Vec<String>,
        /// Memory for each dataset's spatial index, in MiB; a build that would exceed it
        /// is refused and queries run without the index
        #[arg(long, default_value_t = 4096, help_heading = "Memory and spill")]
        geo_mb: u64,
        /// Largest sum of input vertices of one geometry operation (overlay, buffer,
        /// hull, relate); larger ones are a type error
        #[arg(
            long,
            default_value_t = 2_000_000,
            help_heading = "Search, reasoning, and validation"
        )]
        geo_op_vertices: u64,
        /// Never rewrite GeoSPARQL topological properties, whatever a dataset's geo.json
        /// says
        #[arg(long, help_heading = "Search, reasoning, and validation")]
        no_geo_rewrite: bool,
        /// A MapLibre style JSON for the UI's maps (an http(s) URL whose origin the UI's
        /// Content Security Policy allows; the style's tiles, glyphs and sprites must come
        /// from that origin too); without it the UI draws its bundled basemap
        #[arg(
            long,
            value_name = "URL",
            help_heading = "Search, reasoning, and validation"
        )]
        map_style_url: Option<String>,
        /// Largest number of classes, and of predicates, a schema report may have
        #[arg(long, default_value_t = sparkles::schema::DEFAULT_MAX_ENTRIES, help_heading = "Search, reasoning, and validation")]
        schema_max_entries: usize,
        /// Above this many quads, the schema reports of the MCP tools, `check_query` and
        /// the asking pipeline count classes and predicates from the index statistics
        /// instead of scanning the indexes; `off` always scans. `/{ds}/schema` always
        /// scans
        #[arg(long, value_name = "QUADS", default_value_t = state::StatisticsAbove::default(), help_heading = "Search, reasoning, and validation")]
        schema_statistics_above: state::StatisticsAbove,
        // the ceilings of GraphQL requests
        #[cfg(feature = "graphql")]
        #[command(flatten, next_help_heading = "Optional services and models")]
        graphql: graphql::GraphqlServeArgs,
        // what the imports of a ShEx schema may read
        #[command(flatten, next_help_heading = "Search, reasoning, and validation")]
        shex_imports: shex_cmd::ImportArgs,
        /// Fuseki's Graph Store direct naming: a request to /{ds}/{path} that names no
        /// endpoint reads or writes the graph whose IRI is the request URL. Alone, the
        /// flag turns it on for every dataset. `--gsp-direct-naming=NAME` does so for
        /// one dataset, and `=NAME=read` or `=NAME=read-write` sets what it allows.
        #[arg(
            help_heading = "Optional services and models",
            long,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "",
            action = clap::ArgAction::Append,
            value_name = "NAME[=read|read-write]"
        )]
        gsp_direct_naming: Vec<String>,
        /// Do not log one line per request (target `sparkles::access`)
        #[arg(long, help_heading = "Logging, metrics, and tracing")]
        no_access_log: bool,
        /// Disable /$/metrics and stop recording request metrics
        #[arg(long, help_heading = "Logging, metrics, and tracing")]
        no_metrics: bool,
        /// Datasets with their own metric labels; the others share `$other`
        #[arg(long, default_value_t = obs::DEFAULT_METRICS_MAX_DATASETS, help_heading = "Logging, metrics, and tracing")]
        metrics_max_datasets: usize,
        /// Also expose Fuseki's metric names (fuseki_requests, fuseki_requests_good,
        /// fuseki_requests_bad, ...) on /$/metrics, for dashboards built for Fuseki
        #[arg(
            long,
            conflicts_with = "no_metrics",
            help_heading = "Logging, metrics, and tracing"
        )]
        metrics_fuseki_names: bool,
        /// Also serve /$/metrics on this address (HOST:PORT), under the same
        /// authentication; a non-loopback address without --auth-config needs
        /// --allow-open-network
        #[arg(
            long,
            value_name = "HOST:PORT",
            conflicts_with = "no_metrics",
            help_heading = "Logging, metrics, and tracing"
        )]
        metrics_addr: Option<String>,
        /// Budget for the estimated memory of a query's intermediate results, in MiB
        /// (0: unlimited; default 8192, `small`: 1024)
        #[arg(long, help_heading = "Memory and spill")]
        query_memory_mb: Option<u64>,
        /// Estimated memory that all queries and updates may hold together, in MiB: the
        /// query memory pool. A request waits for a share of it before it runs, and a
        /// query whose state outgrows what is left fails with `503`. The default is
        /// half of the memory available to the process (its cgroup limit or the physical
        /// memory) less the caches, and at least 256 MiB; `small` sets 2048. 0 turns the
        /// pool off.
        #[arg(long, help_heading = "Memory and spill")]
        total_query_memory_mb: Option<u64>,
        /// Seconds a request waits for the query memory pool before it answers `503`
        /// with `Retry-After`
        #[arg(long, default_value_t = 2.0, help_heading = "Memory and spill")]
        query_admission_wait: f64,
        /// Whether streamed sorts, groupings, DISTINCT and joins that outgrow their memory
        /// budget write their excess to disk (`on`, the default), do so with every spill
        /// file encrypted under a key held only in memory (`encrypted`), or fail with
        /// their memory budget (`off`). When spill is on by default and its directory
        /// cannot be used, the server warns and runs without spill. `--spill on` and
        /// `--spill encrypted` fail the start instead.
        #[arg(long, value_enum, help_heading = "Memory and spill")]
        spill: Option<SpillMode>,
        /// Directory of the spill files, on a local disk, owned by the server's user and
        /// writable by no other user; a tmpfs or ramfs is refused (default:
        /// `<data>/.spill`)
        #[arg(long, value_name = "DIR", help_heading = "Memory and spill")]
        spill_dir: Option<PathBuf>,
        /// Disk all queries' spill files may reserve together, in MiB, at least 1 (default:
        /// a quarter of the free space of the spill directory at start, at most 64 GiB)
        #[arg(long, help_heading = "Memory and spill")]
        spill_max_mb: Option<u64>,
        /// Disk one query's spill files may reserve, in MiB; a request may lower it with
        /// `spill-mb`
        #[arg(long, default_value_t = 16384, help_heading = "Memory and spill")]
        query_spill_mb: u64,
        /// Budget for the serialized body of a SPARQL query response, in MiB (0: unlimited)
        #[arg(long, default_value_t = 1024, help_heading = "Memory and spill")]
        max_result_mb: u64,
        /// Budget for the serialized body of a Graph Store GET (a graph or whole-dataset
        /// export), in MiB (0: unlimited)
        #[arg(long, default_value_t = 0, help_heading = "Memory and spill")]
        max_export_mb: u64,
        /// Maximum number of rows of any intermediate result
        #[arg(
            long,
            default_value_t = 200_000_000,
            help_heading = "Queries and request limits"
        )]
        max_rows: usize,
        /// Budget for the rows all the operators of one query produce together (0:
        /// unlimited); `max-rows-produced=` lowers it per request
        #[arg(long, default_value_t = 0, help_heading = "Queries and request limits")]
        max_rows_produced: u64,
        /// Honor `validate=false` on writes, which skips write-time validation
        #[arg(long, help_heading = "Authentication and access")]
        allow_unvalidated_writes: bool,
        /// Timeout of SPARQL updates without a `timeout` parameter, in seconds (0: none)
        /// [default: 0]
        #[arg(
            long,
            value_name = "UPDATE_TIMEOUT",
            help_heading = "Queries and request limits"
        )]
        update_timeout: Option<f64>,
        /// Re-materialize stale inferences automatically once a dataset has had no
        /// commit for this many seconds (off by default; each run holds the writer lock)
        #[arg(
            long,
            value_name = "SECS",
            help_heading = "Search, reasoning, and validation"
        )]
        auto_reason: Option<f64>,
        /// With --auto-reason: run at the latest this many seconds after the inferences
        /// became stale, even while writes continue (default: 12 x the debounce)
        #[arg(
            long,
            value_name = "SECS",
            requires = "auto_reason",
            help_heading = "Search, reasoning, and validation"
        )]
        auto_reason_max_delay: Option<f64>,
        /// Keep the closure of each dataset's last materialization in memory, up to this
        /// many derived triples, so that the next run updates it incrementally (0: keep
        /// none; a run then reads it back from a persistent dataset)
        #[arg(long, value_name = "N", default_value_t = state::DEFAULT_REASON_CACHE_TRIPLES, help_heading = "Memory and spill")]
        reason_cache_triples: usize,
        /// The most live queries (`GET /{ds}/live`) running at once on one dataset
        #[arg(
            long,
            value_name = "N",
            default_value_t = 1000,
            help_heading = "Queries and request limits"
        )]
        max_live_queries: usize,
        /// The most live queries one principal runs on a dataset at once
        #[arg(
            long,
            value_name = "N",
            default_value_t = 20,
            help_heading = "Queries and request limits"
        )]
        max_live_queries_per_principal: usize,
        /// A view's maintenance pass that runs longer suspends the view
        #[arg(
            long,
            value_name = "SECS",
            default_value_t = 30.0,
            help_heading = "Queries and request limits"
        )]
        view_pass_timeout: f64,
        /// The memory all views of a dataset may keep together, in MiB (default: no
        /// limit beyond each view's memoryBytes)
        #[arg(long, value_name = "MB", help_heading = "Memory and spill")]
        views_memory: Option<u64>,
        /// Threads that materializations evaluate rules on, shared by all runs (default:
        /// half the cores; 0: all of them, on the pool queries also use)
        #[arg(
            long,
            value_name = "N",
            help_heading = "Search, reasoning, and validation"
        )]
        reason_threads: Option<usize>,
        /// The derived triples a materialization may produce before it fails, for every
        /// run of the server; a request may ask for fewer with `maxInferred` (0: no limit)
        #[arg(long, value_name = "N", default_value_t = state::DEFAULT_REASON_MAX_INFERRED, help_heading = "Search, reasoning, and validation")]
        reason_max_inferred: usize,
        /// The facts one query's query-time reasoning (`reasoning=demand`) may derive,
        /// magic facts aside; a request may ask for fewer with `maxDerived` (0: no limit)
        #[arg(long, value_name = "N", default_value_t = state::DEFAULT_REASON_MAX_DERIVED, help_heading = "Search, reasoning, and validation")]
        reason_max_derived: usize,
        /// Compress responses for clients that accept it: auto or off
        #[arg(
            long,
            default_value = "auto",
            value_name = "MODE",
            help_heading = "Network and HTTP"
        )]
        http_compression: String,
        /// Maximum time ready response data or EOF can remain unread, in seconds
        #[arg(long, env = "SPARKLES_STREAM_IDLE_TIMEOUT", default_value = "60", value_name = "SECONDS", value_parser = parse_stream_timeout, help_heading = "Network and HTTP")]
        stream_idle_timeout: Duration,
        /// Optional absolute streamed-response transfer deadline, in seconds
        #[arg(long, env = "SPARKLES_STREAM_TRANSFER_TIMEOUT", value_name = "SECONDS", value_parser = parse_stream_timeout, help_heading = "Network and HTTP")]
        stream_transfer_timeout: Option<Duration>,
        /// Response compression level: fastest, default (zstd 3, brotli 4, gzip 6), best
        /// or a number for the chosen algorithm
        #[arg(
            long,
            default_value = "default",
            value_name = "LEVEL",
            help_heading = "Network and HTTP"
        )]
        http_compression_level: String,
        /// Response encodings offered, comma-separated
        #[arg(
            long,
            default_value = "zstd,br,gzip,deflate",
            value_name = "LIST",
            help_heading = "Network and HTTP"
        )]
        http_compression_algorithms: String,
        /// Largest decompressed request body or RDF source size, including plain RDF, in MiB
        /// (0: unlimited)
        #[arg(
            long,
            default_value_t = 65536,
            help_heading = "Queries and request limits"
        )]
        max_decompressed_mb: u64,
        /// Largest request body of a SPARQL query (also explain and a /shacl shapes
        /// graph), in MiB (0: unlimited)
        #[arg(
            long,
            default_value_t = 16,
            help_heading = "Queries and request limits"
        )]
        max_query_body_mb: u64,
        /// Largest request body of a SPARQL update, in MiB (0: unlimited); bulk data
        /// goes through the Graph Store or upload endpoints
        #[arg(
            long,
            default_value_t = 256,
            help_heading = "Queries and request limits"
        )]
        max_update_body_mb: u64,
        /// Largest request body of an admin (/$/…) request or a prefix change, in MiB
        /// (0: unlimited)
        #[arg(
            long,
            default_value_t = 16,
            help_heading = "Queries and request limits"
        )]
        max_admin_body_mb: u64,
        /// Largest body of a Graph Store write or upload, in MiB, counted after HTTP
        /// decompression (0: unlimited)
        #[arg(
            long,
            default_value_t = 4096,
            help_heading = "Queries and request limits"
        )]
        max_upload_mb: u64,
        /// Refuse (507) to spool a request body to the temporary directory, and to commit
        /// to a persistent dataset or write an N-Quads backup in the data directory,
        /// once that would leave less than this much free disk space, in MiB (0: no
        /// check)
        #[arg(long, default_value_t = 1024, help_heading = "Datasets and storage")]
        min_free_disk_mb: u64,
        /// Largest size of an in-memory dataset, in MiB: a commit that would grow one
        /// past it is refused with 507 (0: unlimited)
        #[arg(long, default_value_t = 4096, help_heading = "Datasets and storage")]
        max_mem_dataset_mb: u64,
        /// Default storage quota of a persistent dataset, in MiB of its directory on
        /// disk: a write that would take a dataset past it is refused with 507 (0:
        /// unlimited); PUT /$/quota/{ds} or `sparkles quota` sets one per dataset
        #[arg(long, default_value_t = 0, help_heading = "Datasets and storage")]
        max_dataset_mb: u64,
        /// On SIGTERM or SIGINT, seconds to let requests in flight finish before they
        /// are cancelled (a cancelled write commits nothing)
        #[arg(
            long,
            default_value_t = 20.0,
            value_name = "SECS",
            help_heading = "Queries and request limits"
        )]
        shutdown_grace: f64,
        /// Report ready while a dataset that failed to open stays closed; the server is
        /// still `degraded` in GET /$/ready
        #[arg(long, help_heading = "Datasets and storage")]
        ready_ignore_failed: bool,
        /// What the licence gate of the resource catalog does with data that may not be
        /// redistributed: `warn` reports it, `enforce` refuses it
        #[arg(long, value_enum, default_value_t = resources::license::Policy::Warn, help_heading = "Datasets and storage")]
        license_policy: resources::license::Policy,
        /// Stop the server when a dataset fails to open, instead of serving the others
        /// degraded
        #[arg(long, help_heading = "Datasets and storage")]
        require_all_datasets: bool,
        /// Datasets opened at once at startup (default: the number of cores, at most 4)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..), help_heading = "Datasets and storage")]
        open_threads: Option<u32>,
        /// Where request work runs on a processor with performance and efficiency cores:
        /// `auto` runs it on the performance cores while at most one request per
        /// performance core is in flight and sizes the query pool to leave room for it,
        /// `all` lets every thread run anywhere. RAYON_NUM_THREADS still sets the query
        /// pool's size
        #[arg(long, value_enum, default_value_t = RequestCpus::Auto, help_heading = "Queries and request limits")]
        request_cpus: RequestCpus,
        /// Background tasks (compaction, clones, reasoning, full-text builds, N-Quads
        /// backups) that run at once; more wait, queued (0: no limit). Backup repository
        /// tasks have their own --backup-max-tasks
        #[arg(long, default_value_t = state::DEFAULT_MAX_TASKS, help_heading = "Queries and request limits")]
        max_tasks: usize,
        /// Clones that run at once, within --max-tasks; more wait, queued (0: only
        /// --max-tasks limits them)
        #[arg(long, default_value_t = state::DEFAULT_MAX_CLONES, help_heading = "Queries and request limits")]
        max_clones: usize,
        #[command(flatten, next_help_heading = "Datasets and storage")]
        auto_compact: compaction::AutoCompactArgs,
        /// Limit a request class per client: CLASS[@DATASET]=RATE[,burst=N]
        /// [,concurrency=N][,client-concurrency=N][,failure-cost=N] or CLASS=off; classes
        /// auth, query, update, admin (e.g. query=100/s,burst=200)
        #[arg(long, value_name = "SPEC", help_heading = "Queries and request limits")]
        rate_limit: Vec<String>,
        /// JSON file of rate limits (re-read on SIGHUP); --rate-limit flags apply on top
        #[arg(long, value_name = "FILE", help_heading = "Queries and request limits")]
        rate_limit_config: Option<PathBuf>,
        /// Proxy (address, CIDR, or `unix` for the Unix socket) whose forwarding header
        /// names the client for rate limiting and the auth layer's limits
        #[arg(long, value_name = "CIDR", help_heading = "Queries and request limits")]
        rate_limit_trusted_proxy: Vec<String>,
        /// The header trusted proxies name the client in: x-forwarded-for (the default)
        /// or forwarded; the other one is ignored
        #[arg(
            long,
            value_name = "HEADER",
            help_heading = "Queries and request limits"
        )]
        rate_limit_trusted_proxy_header: Option<String>,
        /// Export traces and metrics over OTLP (also enabled by OTEL_EXPORTER_OTLP_ENDPOINT
        /// and the other OTEL_* variables)
        #[arg(long, help_heading = "Logging, metrics, and tracing")]
        otel: bool,
        /// Record query and update text (db.query.text) and plan operator descriptions in
        /// spans; they may hold data
        #[arg(long, help_heading = "Logging, metrics, and tracing")]
        otel_query_text: bool,
        /// One span per executed plan operator, synthesized from the recorded timings
        #[arg(long, help_heading = "Logging, metrics, and tracing")]
        otel_plan_spans: bool,
        /// Export log events over OTLP too (also OTEL_LOGS_EXPORTER=otlp)
        #[arg(long, help_heading = "Logging, metrics, and tracing")]
        otel_logs: bool,
        /// Enable authentication and per-dataset authorization from this TOML file
        /// (re-read on SIGHUP); without it the server is open
        #[arg(long, value_name = "FILE", help_heading = "Authentication and access")]
        auth_config: Option<PathBuf>,
        /// Backup repositories and policies from this TOML file (read-only through the
        /// API; re-read on SIGHUP)
        #[cfg(feature = "backup")]
        #[arg(
            long,
            value_name = "FILE",
            env = "SPARKLES_BACKUP_CONFIG",
            help_heading = "Datasets and storage"
        )]
        backup_config: Option<PathBuf>,
        /// Backup, restore, verify and GC tasks that run at once; more wait, queued
        #[cfg(feature = "backup")]
        #[arg(long, default_value_t = 2, help_heading = "Datasets and storage")]
        backup_max_tasks: usize,
        /// Serve HTTPS with this PEM certificate chain (the server's certificate first;
        /// with --tls-key). HTTP/2 and HTTP/1.1 are negotiated through ALPN, and the files
        /// are read again on SIGHUP and when they change. Most deployments terminate TLS
        /// at a reverse proxy instead
        #[arg(
            long,
            value_name = "FILE",
            requires = "tls_key",
            help_heading = "Authentication and access"
        )]
        tls_cert: Option<PathBuf>,
        /// The PEM private key of --tls-cert (PKCS#8, PKCS#1 or SEC1)
        #[arg(
            long,
            value_name = "FILE",
            requires = "tls_cert",
            help_heading = "Authentication and access"
        )]
        tls_key: Option<PathBuf>,
        /// PEM CA bundle verifying optional mutual-TLS client certificates (static peer roster)
        #[arg(
            long,
            value_name = "FILE",
            requires = "tls_cert",
            help_heading = "Authentication and access"
        )]
        tls_client_ca: Option<PathBuf>,
        /// Static peer allowlist (TOML/JSON) mapping leaf SPKI SHA-256 to replication peers
        #[arg(long, value_name = "FILE", help_heading = "Replication")]
        peer_roster_file: Option<PathBuf>,
        /// Primary server URL for CLI-configured read replicas (used with --replicate)
        #[arg(long, value_name = "URL", help_heading = "Replication")]
        replica_of: Option<String>,
        /// Dataset to replicate from --replica-of (`ds` or `local=remote`, repeatable)
        #[arg(long, value_name = "DATASET", help_heading = "Replication")]
        replicate: Vec<String>,
        /// File containing the bearer token sent by followers (re-read per request)
        #[arg(long, value_name = "FILE", help_heading = "Replication")]
        replication_token_file: Option<PathBuf>,
        /// TOML replication configuration file (reloaded on SIGHUP)
        #[arg(long, value_name = "FILE", help_heading = "Replication")]
        replication_config: Option<PathBuf>,
        /// Default maximum seconds to wait for `minCommit` / `Sparkles-Min-Commit` (default 10, max 60)
        #[arg(long, value_name = "SECS", help_heading = "Replication")]
        min_commit_wait: Option<u64>,
        /// How long a primary retains history generations for a known follower (e.g. `1h`, `30m`, or seconds; default `1h`; `0` disables holds)
        #[arg(
            long,
            value_name = "DUR",
            value_parser = replication::config::parse_duration_or_secs,
            help_heading = "Replication"
        )]
        replication_hold_ttl: Option<Duration>,
        /// Idle TTL for an open primary replication capture lease (e.g. `1h`, `30m`, or seconds; default `1h`)
        #[arg(
            long,
            value_name = "DUR",
            value_parser = replication::config::parse_duration_or_secs,
            help_heading = "Replication"
        )]
        replication_capture_ttl: Option<Duration>,
        /// Maximum concurrent open replication captures per dataset (default 4)
        #[arg(long, value_name = "N", help_heading = "Replication")]
        replication_max_captures: Option<usize>,
        /// Listen on this Unix socket (mode 0660) instead of TCP; with auth, trusted
        /// proxy headers can then be limited to the socket (`proxy.trusted = ["unix"]`)
        #[arg(long, value_name = "PATH", help_heading = "Network and HTTP")]
        unix_socket: Option<PathBuf>,
        /// Reload when a file of --settings, --model-config, --auth-config,
        /// --backup-config or --rate-limit-config changes, as on SIGHUP. The files are
        /// read every 2 s, through symlinks, so an updated Kubernetes ConfigMap or Secret
        /// volume is seen too
        #[arg(
            help_heading = "Datasets and storage",
            long,
            env = "SPARKLES_WATCH_CONFIG",
            value_parser = clap::builder::BoolishValueParser::new()
        )]
        watch_config: bool,
        /// Serve without --auth-config on a non-loopback --host, which is refused
        /// otherwise: every client that can reach the port may then read, write and
        /// administer every dataset
        #[arg(
            help_heading = "Authentication and access",
            long,
            env = exposure::ALLOW_OPEN_NETWORK_ENV,
            value_parser = clap::builder::BoolishValueParser::new()
        )]
        allow_open_network: bool,
        /// A browser origin (scheme://host[:port]) whose pages may call the API
        /// cross-origin, without credentials (repeatable; with --auth-config, added to
        /// `cors.origins`). Without auth, such a page may do everything the server
        /// allows. By default no other origin gets CORS headers
        #[arg(
            long,
            value_name = "ORIGIN",
            help_heading = "Authentication and access"
        )]
        cors_origin: Vec<String>,
        /// A host name clients reach the server by without --auth-config, such as a
        /// reverse proxy's (repeatable). An open server answers only IP addresses,
        /// localhost, --host and these names, and refuses any other `Host` with 421,
        /// which stops web pages that rebind their DNS name to it; with auth, the same
        /// holds for requests carrying trusted proxy headers from loopback or the Unix
        /// socket
        #[arg(long, value_name = "NAME", help_heading = "Network and HTTP")]
        public_host: Vec<String>,
        /// Who may use POST /$/format: on (every caller the server admits), authenticated
        /// (not the anonymous principal) or off
        #[cfg(feature = "fmt")]
        #[arg(long, value_enum, default_value_t = state::FormatEndpoint::On, value_name = "MODE", help_heading = "Optional services and models")]
        format_endpoint: state::FormatEndpoint,
        /// Largest request body of POST /$/format, in MiB (0: unlimited)
        #[cfg(feature = "fmt")]
        #[arg(
            long,
            default_value_t = 16,
            help_heading = "Optional services and models"
        )]
        format_max_mb: u64,
        /// Seconds a POST /$/format request may take, waiting for a slot included
        #[cfg(feature = "fmt")]
        #[arg(
            long,
            default_value_t = 10.0,
            value_name = "SECS",
            help_heading = "Optional services and models"
        )]
        format_timeout: f64,
        #[cfg(feature = "mcp")]
        #[command(flatten, next_help_heading = "Optional services and models")]
        mcp: mcp::http::ServeArgs,
    },
    /// Authentication: hashes, tokens, configuration checks
    #[cfg(feature = "auth")]
    Auth {
        #[command(subcommand)]
        cmd: auth::cli::AuthCmd,
    },
    /// Serve databases or files to LLM agents over the Model Context Protocol (JSON-RPC
    /// on stdin/stdout): read-only tools for schema discovery and bounded queries
    #[cfg(feature = "mcp")]
    Mcp(mcp::McpArgs),
    /// Answer a question about a database with the configured models (C18 §4): ground,
    /// draft, check, run, repair and summarize, printing the checked query, its rows and
    /// the tokens used
    #[cfg(feature = "mcp")]
    Ask(ask::AskArgs),
    /// Ingest documents into a database (C18 §7): convert Markdown, HTML and PDF, register
    /// each as a source and propose its facts on a review branch, or draft a mapping for a
    /// CSV or TSV file
    #[cfg(feature = "mcp")]
    Ingest(ingest::IngestArgs),
    /// Agent memory (C18 §10.1): import the memory and instruction files of coding agents,
    /// keep them in sync, and print the brief, recall, queries and facts
    #[cfg(feature = "memory")]
    Memory(memory_cmd::MemoryArgs),
    /// GraphRAG community reports (C22 §2.2): build or refresh a dataset's reports, and
    /// print their status and titles
    #[cfg(feature = "memory")]
    Graphrag(graphrag::cli::GraphragArgs),
    /// Format SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD and SHACLC: print, check
    /// (--check, -l) or rewrite (--write)
    #[cfg(feature = "fmt")]
    Fmt(fmt::FmtArgs),
    /// Lint SPARQL, Turtle and TriG: unused and undefined prefixes, unused and unbound
    /// variables, cartesian products, FILTER scope, language tags, datatypes and more
    /// (--fix applies the safe fixes)
    #[cfg(feature = "fmt")]
    Lint(fmt::lint::LintArgs),
    /// A language server for editors (stdio): formatting, syntax diagnostics, lint findings
    /// and their quick fixes for the languages `sparkles fmt` formats
    #[cfg(feature = "fmt")]
    Lsp(lsp::LspArgs),
    /// Manage full-text, spatial, and vector indexes
    Index {
        #[command(subcommand)]
        cmd: index_cmd::IndexCmd,
    },
    /// Build, rebuild or inspect a database's full-text index
    TextIndex(index_cmd::TextIndexArgs),
    /// The dictionaries of the ja-dict, zh-dict and ko-dict full-text analyzers: fetch
    /// a pinned source with a verified hash, install a local one, or list them
    #[cfg(feature = "text-cjk-dict")]
    TextDict(text_dict_cmd::TextDictArgs),
    /// Vector indexes for spk:vectorSearch: create, drop, rebuild, list, status (locally
    /// with --loc, or with --server)
    Vector(vector_cmd::VectorArgs),
    /// Build, rebuild or inspect a database's spatial index (GeoSPARQL)
    GeoIndex(geo_index_cmd::IndexArgs),
    /// Bulk load RDF files, and CSV and TSV tables, into a database (creates it if
    /// needed)
    Load {
        #[arg(long, required_unless_present = "server")]
        loc: Option<PathBuf>,
        /// Load triples into this named graph
        #[arg(long)]
        graph: Option<String>,
        files: Vec<PathBuf>,
        #[command(flatten)]
        csv: csv_cmd::CsvArgs,
        /// Compression of the files: auto (magic bytes, then the extension), none, gzip,
        /// xz, bzip2, zstd, brotli or lz4
        #[arg(long, default_value = "auto")]
        compression: String,
        /// Input parsing: auto preserves parallel file parsing and streams large
        /// compressed documents; streaming uses a reader; buffered holds the whole
        /// decompressed document in memory
        #[arg(long, default_value = "auto", value_name = "auto|streaming|buffered")]
        parse_mode: sparkles::io::ParseMode,
        /// Per-source auto buffering cutoff in decompressed bytes (Turtle/TriG:
        /// 134217728; other structured formats: 8388608); zero skips probing
        #[arg(long, value_name = "BYTES")]
        auto_buffer_bytes: Option<usize>,
        /// JSON-LD inputs obey the streaming profile's context/type key ordering
        #[arg(long)]
        jsonld_streaming: bool,
        /// Skip the validation of IRIs and language tags, for data whose IRIs are not all
        /// valid (DBpedia's, for one); syntax errors still fail the load
        #[arg(long)]
        lenient: bool,
        /// Warn about suspicious IRIs and language tags before loading (scheme rules,
        /// percent-encoding, extlang, …), at the cost of a second parse of the files
        #[arg(long)]
        check: bool,
        /// With --check: load nothing when any IRI or language tag has a warning
        #[arg(long, requires = "check")]
        strict: bool,
        /// A message recorded with the commit (shown by `log` and in /$/commits)
        #[arg(long)]
        message: Option<String>,
        /// A server to send this to instead of a local database (with --dataset)
        #[arg(long, env = "SPARKLES_SERVER")]
        server: Option<String>,
        /// The dataset on --server
        #[arg(long)]
        dataset: Option<String>,
        /// Allow plain http to a --server other than localhost
        #[arg(long)]
        insecure_http: bool,
    },
    /// Run a SPARQL query against a database or files
    Query {
        /// Database directory
        #[arg(long)]
        loc: Option<PathBuf>,
        /// Data files to query (loaded into memory)
        #[arg(long)]
        data: Vec<PathBuf>,
        /// File containing the query
        #[arg(long)]
        query: Option<PathBuf>,
        /// Output format: text, json, xml, csv, tsv, sparkles (graphs: ttl, nt, nq, trig, jsonld,
        /// rdfxml, trix, rt, rpb, rj)
        #[arg(long, default_value = "text")]
        results: String,
        /// Engine execution mode (streaming text output uses TSV). Without it, a local
        /// query runs in `auto` mode, except for `text` output, whose table needs every row
        /// first, and a remote query runs in the server's default mode
        #[arg(long, value_parser = ["eager", "streaming", "auto"])]
        execution: Option<String>,
        /// Print the query plan instead of executing
        #[arg(long)]
        explain: bool,
        /// Follow the query on --server as a live query: print the result, then the rows
        /// each commit adds (+) and removes (-), or JSON lines with --results json
        #[arg(long, conflicts_with_all = ["explain", "at"])]
        live: bool,
        /// Print the executed plan and timing after the results
        #[arg(long)]
        time: bool,
        #[arg(long)]
        timeout: Option<f64>,
        /// Query a past state: N, commit:N, time:<RFC 3339>, snapshot:NAME (needs --loc)
        #[arg(long)]
        at: Option<String>,
        /// Budget for the estimated memory of intermediate results, in MiB (0: unlimited)
        #[arg(long, default_value_t = 0)]
        memory_mb: u64,
        /// Query string (if --query is not given)
        text: Option<String>,
        /// A server to send this to instead of a local database (with --dataset)
        /// Defaults to SPARKLES_SERVER when --loc and --data are absent.
        #[arg(long)]
        server: Option<String>,
        /// The dataset on --server
        #[arg(long)]
        dataset: Option<String>,
        /// Allow plain http to a --server other than localhost
        #[arg(long)]
        insecure_http: bool,
        /// RDFS on read: match the RDFS closure of each graph with respect to the schema
        /// in this file, as Fuseki's --rdfs does
        #[arg(long, value_name = "FILE", conflicts_with = "rdfs_graph")]
        rdfs: Option<PathBuf>,
        /// RDFS on read with the schema in this graph of the database: `default` or an IRI
        #[arg(long, value_name = "GRAPH")]
        rdfs_graph: Option<String>,
        /// Reasoning: `materialized` (the default) reads the inferred graph, `demand`
        /// derives the facts the query needs from the rules when it runs, without the
        /// inferred graph, and `false` reads the asserted data alone
        #[arg(long, value_name = "MODE", value_parser = ["materialized", "true", "demand", "false"])]
        reasoning: Option<String>,
        /// The rules of `--reasoning demand`: rdfs, rdfs-simple or owl-rl (default: the
        /// profile of the last materialization)
        #[arg(long, value_name = "PROFILE", conflicts_with = "rules")]
        profile: Option<String>,
        /// A Jena rule file for `--reasoning demand`, backward rules included
        #[arg(long, value_name = "FILE")]
        rules: Option<PathBuf>,
        /// The facts `--reasoning demand` may derive for the query, magic facts aside
        /// (default 1,000,000; 0: no limit)
        #[arg(long, value_name = "N")]
        max_derived: Option<usize>,
        /// How DESCRIBE describes a resource: cbd, scbd or outgoing (default: the
        /// database's setting, see `describe-settings`)
        #[arg(long, value_name = "MODE")]
        describe: Option<String>,
        /// DESCRIBE adds the rdfs:label and skos:prefLabel of the IRIs it links to
        #[arg(long)]
        describe_labels: bool,
        /// DESCRIBE adds the reifiers of the triples it describes
        #[arg(long)]
        describe_reifiers: bool,
        /// DESCRIBE writes at most this many triples per query (it can only lower the
        /// dataset's limit)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        describe_max_triples: Option<u64>,
        /// DESCRIBE follows blank nodes this many steps deep at most (it can only lower
        /// the dataset's limit)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        describe_max_depth: Option<u32>,
        // where SERVICE may connect in a local run (a --server applies its own policy)
        #[command(flatten)]
        outbound: outbound::OutboundArgs,
    },
    /// Run a SPARQL update against a database
    Update(cli_update::Args),
    /// Apply RDF Patch files to a database, one commit per file, or send them to a
    /// server's patch endpoint
    Patch(patch_cmd::PatchArgs),
    /// Write the database, or a dataset on a server, in any RDF syntax (N-Quads by
    /// default), to stdout or a file
    Dump(dump_cmd::DumpArgs),
    /// Write-time validation of a database (SHACL, or ShEx with --lang shex): status,
    /// set, or turn off
    #[cfg(any(feature = "shacl", feature = "shex"))]
    Validation(validation_cmd::ValidationArgs),
    /// The storage quota of a persistent dataset: print it, set it (--max-mb), or go
    /// back to the default (--default)
    Quota(quota_cmd::QuotaArgs),
    /// Layered dataset settings: read and change them on a server, apply or check a
    /// settings file of serve --settings
    Settings(settings_cmd::SettingsArgs),
    /// Runtime values of model secrets on a running server: list them, store one from
    /// standard input or a prompt that does not echo, or remove one
    Secrets(secrets_cmd::SecretsArgs),
    /// Outbound notifications on a running server: their delivery status, and a test
    /// send to one channel
    Notify(notify_cmd::NotifyArgs),
    /// The model store of local models: pull pinned snapshots from the Hugging Face
    /// Hub with verified hashes, list and verify them, or remove one
    Models(models_cmd::ModelsArgs),
    /// Manage datasets in a stopped server's catalog or on a running server
    Dataset {
        #[command(subcommand)]
        cmd: dataset_cmd::DatasetCmd,
    },
    /// Browse, register and load checksum-pinned catalog sources on a running server
    #[cfg(feature = "auth")]
    Source(resources_cmd::SourceArgs),
    /// Show or change a dataset's automatic compaction settings, on a local database or
    /// on a server
    Compaction(compaction_cmd::CompactionArgs),
    /// Manage incremental views, on a local database or on a server
    Views(views_cmd::ViewsArgs),
    /// Ask a server whether it is ready (GET /$/ready), over HTTPS or HTTP: exit status 0
    /// when it answers 200. The container image's health check runs it.
    #[cfg(feature = "auth")]
    Ping(ping_cmd::PingArgs),
    /// Show or change how DESCRIBE describes a resource in a dataset (cbd, scbd or
    /// outgoing, labels, reifiers and limits), on a local database or on a server
    DescribeSettings(describe_cmd::DescribeArgs),
    /// Named snapshots (pins that keep a commit readable) and history retention
    Snapshot {
        #[command(subcommand)]
        cmd: SnapshotCmd,
    },
    /// Graph algorithms on a database: run PageRank, communities, similarity and
    /// embeddings, write the results back, and manage named projections
    Algo {
        #[command(subcommand)]
        cmd: algo_cmd::AlgoCmd,
    },
    /// The OWL 2 ontology of a database's graphs: its summary, its axioms, its profile
    /// checks and edits, and the check of an ontology file
    #[cfg(feature = "ontology")]
    Ontology {
        #[command(subcommand)]
        cmd: ontology_cmd::OntologyCmd,
    },
    /// Stored, parameterized queries of a database: list, get, put, delete and run them
    Queries {
        #[command(subcommand)]
        cmd: queries_cmd::QueriesCmd,
    },
    /// GraphQL over a database: run a document, and print, install, delete or draft
    /// the mapping schema
    #[cfg(feature = "graphql")]
    Graphql(graphql::GraphqlArgs),
    /// Merge updates into a freshly built index generation
    Compact {
        #[arg(long)]
        loc: PathBuf,
        /// Compact only when the dataset's compaction policy (its compaction.json and
        /// the defaults) says a compaction is due
        #[arg(long)]
        if_due: bool,
        /// Whether to rewrite only the index blocks the delta touches: auto, off or
        /// always (default: the dataset's partial setting, else auto)
        #[arg(long, value_name = "MODE")]
        partial: Option<String>,
    },
    /// Add the numeric column (vocab.num) to a database whose current index was built
    /// without it. With the column, a FILTER or ORDER BY on numeric literals that are
    /// not in canonical form reads their values without decoding their keys. A load or
    /// compaction writes it, together with the sparse vocabulary index (vocab.idx) that
    /// every generation has.
    VocabIndex {
        #[arg(long)]
        loc: PathBuf,
    },
    /// Manage backups. Without a subcommand, write a compressed
    /// N-Quads dump of --loc to --out (zstd unless --compress says otherwise)
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Backup {
        #[arg(long, required = true)]
        loc: Option<PathBuf>,
        #[arg(long, default_value = "./backups")]
        out: PathBuf,
        #[command(flatten)]
        compress: CompressArgs,
        #[command(flatten)]
        license: resources::export::LocalArgs,
        #[cfg(feature = "backup")]
        #[command(subcommand)]
        cmd: Option<backup_cmd::BackupCmd>,
    },
    /// Backup repositories: add, list, show, test, verify, remove, gc, locks
    #[cfg(feature = "backup")]
    Repo {
        #[command(subcommand)]
        cmd: backup_cmd::RepoCmd,
    },
    /// Manage dataset replication: status, promote, demote, pause, resume, reseed, follow
    Replication(replication::cli::ReplicationCmd),
    /// Print the OpenAPI 3.1 description of the HTTP API (also served at
    /// /$/openapi.json and /$/openapi.yaml)
    Openapi {
        /// json or yaml
        #[arg(long, value_enum, default_value_t = openapi::OutputFormat::Json)]
        format: openapi::OutputFormat,
    },
    /// Print a shell completion script: bash, zsh, fish, elvish or powershell
    Completions(cli_docs::CompletionsArgs),
    /// Write man pages for sparkles and each of its subcommands
    Man(cli_docs::ManArgs),
    /// Copy a database into a new, independent one (same data and blank nodes, new
    /// dataset id)
    Clone {
        /// Source database directory
        #[arg(long)]
        loc: PathBuf,
        /// Destination directory (must not exist, or be empty)
        #[arg(long)]
        to: PathBuf,
        /// `copy` the materialized inferences and reasoning status, or `drop` them
        #[arg(long, default_value = "copy")]
        inferences: String,
        /// clone a past state: N, commit:N, time:<RFC 3339>, snapshot:NAME
        #[arg(long)]
        at: Option<String>,
        /// Copy only this graph (repeatable): `default`, a graph IRI, or an IRI pattern
        /// with `*`; the inferred graph is copied only when named
        #[arg(long = "graph", value_name = "GRAPH")]
        graphs: Vec<String>,
        /// `auto` shares the source's index files by reflink or copy when it has no
        /// changes since its last compaction, `link` uses hard links first, `rebuild`
        /// always rebuilds
        #[arg(long, default_value = "auto")]
        mode: String,
    },
    /// The branches of a database: list, create, show, delete, protect
    Branch {
        #[command(subcommand)]
        cmd: branch_cmd::BranchCmd,
    },
    /// Canonical git serialization and branch export
    Git {
        #[command(subcommand)]
        cmd: git_cmd::GitCmd,
    },
    /// Merge a branch into another (main by default); exits 2 when conflicts stopped it
    Merge(branch_cmd::MergeArgs),
    /// Undo a commit on the --branch branch (main by default) with a new commit; exits 2
    /// when conflicts stopped it
    Revert(branch_cmd::RevertArgs),
    /// Apply a commit of another branch to the --branch branch (main by default) with a
    /// new commit; exits 2 when conflicts stopped it
    CherryPick(branch_cmd::CherryPickArgs),
    /// Print database statistics
    Stats {
        #[arg(long)]
        loc: PathBuf,
        /// Also print the predicate patterns: their number, the subjects per pattern and
        /// the size of the table
        #[arg(long)]
        patterns: bool,
    },
    /// Verify a database without modifying it (safe next to a running server); exits
    /// 0 when clean, 1 on errors, 2 on warnings only
    Check {
        /// Database directory
        #[arg(long, required_unless_present = "data", conflicts_with = "data")]
        loc: Option<PathBuf>,
        /// Server data directory: check every database in its `databases/`
        #[arg(long)]
        data: Option<PathBuf>,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
        /// Metadata only: no block decoding, no per-key vocabulary or checksum pass
        #[arg(long)]
        quick: bool,
    },
    /// Upgrade a stopped server's databases (--data) or one database (--loc) to the
    /// file versions this release writes; --check lists their versions and the steps
    /// without changing anything. Exits 1 when a database is outside the window
    Migrate(migrate_cmd::MigrateArgs),
    /// The quads added and removed between two commits (N, commit:N, time:<RFC 3339>,
    /// snapshot:NAME, head)
    Diff {
        #[arg(long)]
        loc: PathBuf,
        from: String,
        #[arg(default_value = "head")]
        to: String,
        /// only this graph (an IRI, or `default`)
        #[arg(long)]
        graph: Option<String>,
        /// diff (lines marked + and -), json, count, patch (RDF Patch) or
        /// patch-binary (RDF Patch in RDF Thrift)
        #[arg(long, default_value = "diff")]
        format: String,
    },
    /// The recorded changes of a range of commits, from the change log: the quads added
    /// and removed, and the commit, time and author of each change
    History {
        #[arg(long)]
        loc: PathBuf,
        /// a subject (an IRI, or an N-Triples term); repeat for several
        #[arg(long)]
        subject: Vec<String>,
        /// a predicate IRI; repeat for several
        #[arg(long)]
        predicate: Vec<String>,
        /// an object (an IRI, or an N-Triples term such as '"Ann"@en'); repeat for several
        #[arg(long)]
        object: Vec<String>,
        /// a graph IRI, or `default`; repeat for several
        #[arg(long)]
        graph: Vec<String>,
        /// the first commit read (N, commit:N, time:<RFC 3339>, snapshot:NAME, head)
        #[arg(long)]
        from: Option<String>,
        /// the last commit read (by default the head)
        #[arg(long)]
        to: Option<String>,
        /// only additions (add) or only removals (remove)
        #[arg(long)]
        op: Option<String>,
        /// the most changes listed
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// newest commits first
        #[arg(long)]
        desc: bool,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// List the database's commits (works while a server holds the database)
    Log {
        #[arg(long)]
        loc: PathBuf,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// only commits before this seq (newest first)
        #[arg(long, conflicts_with = "after")]
        before: Option<u64>,
        /// only commits after this seq (oldest first)
        #[arg(long)]
        after: Option<u64>,
        /// one commit: N, commit:N or head
        #[arg(long, conflicts_with_all = ["before", "after"])]
        at: Option<String>,
        /// text or json
        #[arg(long, default_value = "text")]
        format: String,
    },
    /// Materialize inferences (rdfs, rdfs-simple, owl-rl or a Jena rules file), show
    /// their status, or check the data for OWL 2 RL inconsistencies
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Infer {
        #[command(subcommand)]
        cmd: Option<InferCmd>,
        #[command(flatten)]
        args: InferArgs,
    },
    /// Print the schema of a database (or data files): classes and predicates with exact
    /// counts and their RDFS/OWL declarations; exits with status 2 when a budget is exceeded
    Schema {
        /// Database directory
        #[arg(long)]
        loc: Option<PathBuf>,
        /// Data files (loaded into memory)
        #[arg(long)]
        data: Vec<PathBuf>,
        /// Graph whose triples are counted: `default`, `union` (all graphs) or a graph IRI
        #[arg(long, default_value = "default")]
        graph: String,
        /// Graph read for declarations (default: the same as --graph)
        #[arg(long)]
        declared_graph: Option<String>,
        /// Leave materialized inferences (`urn:x-sparkles:inferred`) out of the counts
        #[arg(long)]
        no_inferences: bool,
        /// Declarations to read: `asserted`, or `all` (including inferred ones)
        #[arg(long, default_value = "asserted")]
        declared: String,
        /// Output format: text, json, void (the VoID description in Turtle) or turtle
        /// (the VoID description and the declarations in Turtle)
        #[arg(long, default_value = "text")]
        format: String,
        /// Timeout in seconds
        #[arg(long)]
        timeout: Option<f64>,
        /// Largest number of classes, and of predicates
        #[arg(long, default_value_t = sparkles::schema::DEFAULT_MAX_ENTRIES)]
        max_entries: usize,
        /// List, for each predicate, the classes of its subjects with their triples
        #[arg(long, conflicts_with = "draft_shapes")]
        subject_classes: bool,
        /// SHACL shapes for the constraints layer: `guard` (the database's write-time
        /// validation), `default`, a graph IRI, or `none` (repeatable; default: the
        /// write-time validation's shapes, if it has SHACL validation)
        #[arg(long, value_name = "SOURCE", conflicts_with = "draft_shapes")]
        shapes: Vec<String>,
        /// Draft SHACL shapes (or, with --format shexc, a ShEx schema) from the data
        /// instead of printing the schema; --format is then turtle, shaclc (the SHACL
        /// Compact Syntax), shexc or json
        #[arg(long)]
        draft_shapes: bool,
        /// Draft a constraint when at least this share of the instances it applies to
        /// satisfy it, in (0, 1]
        #[arg(long, default_value_t = 1.0, requires = "draft_shapes")]
        support: f64,
        /// Draft closed shapes
        #[arg(long, requires = "draft_shapes")]
        closed: bool,
        /// Largest sh:in list (0: none)
        #[arg(long, default_value_t = sparkles::schema::draft::DEFAULT_MAX_IN, requires = "draft_shapes")]
        max_in: usize,
        /// Largest sh:maxCount drafted (0: none)
        #[arg(long, default_value_t = sparkles::schema::draft::DEFAULT_MAX_COUNT, requires = "draft_shapes")]
        max_count: u64,
        /// Most inverse property shapes drafted per class (0: none)
        #[arg(long, default_value_t = sparkles::schema::draft::DEFAULT_MAX_INVERSE, requires = "draft_shapes")]
        max_inverse: usize,
        /// Draft or profile only this class (IRI; repeatable)
        #[arg(long, value_name = "IRI")]
        class: Vec<String>,
        /// Skip classes with fewer instances
        #[arg(long, default_value_t = 1, requires = "draft_shapes")]
        min_instances: u64,
        /// Draft from the data with its materialized inferences (drafts leave them out
        /// by default, as write-time validation does)
        #[arg(long, requires = "draft_shapes", conflicts_with = "no_inferences")]
        with_inferences: bool,
        /// Print per-class property profiles instead of the schema: the predicates the
        /// instances of each class (or of each --class) use, and the predicates that point
        /// at them; --format is text or json
        #[arg(long, conflicts_with_all = ["draft_shapes", "subject_classes", "diff"])]
        profiles: bool,
        /// Print what changed in the schema since this state instead of the schema: a
        /// commit (`N` or `commit:N`), `time:<RFC 3339>` or `snapshot:<name>`; --format is
        /// text or json
        #[arg(long, value_name = "AT", conflicts_with_all = ["draft_shapes", "subject_classes"])]
        diff: Option<String>,
        /// The later state of --diff (default: the head)
        #[arg(long, value_name = "AT", requires = "diff")]
        to: Option<String>,
    },
    /// Validate data against SHACL shapes or convert shapes files between syntaxes
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Shacl {
        #[command(subcommand)]
        cmd: Option<ShaclCmd>,
        #[command(flatten)]
        args: ShaclValidateArgs,
    },
    /// ShEx: validate a database (or data files) against a schema and a shape map
    /// (exits with status 1 when an association does not conform), or print schemas
    Shex(shex_cmd::ShexArgs),
    // convert (riot), qparse, uparse, compare (rdfdiff), iri, langtag, rsparql, rupdate,
    // rset
    #[command(flatten)]
    Tools(tools::ToolCmd),
    /// Configurations of other servers: import one as serve flags, dataset settings and
    /// an auth configuration, or check what converts
    ///
    /// Sources: fuseki (Apache Jena Fuseki's config.ttl, the service files of
    /// run/configuration/, and shiro.ini or the password file of fuseki:passwd).
    Config(config_cmd::ConfigArgs),
    /// CSV and TSV tables: convert them to RDF without loading, or print the CSVW
    /// metadata of the default mapping
    Csv(csv_cmd::CsvCmdArgs),
    /// R2RML, RML and YARRRML mappings: run, check and convert them, draft one from a
    /// SQLite database, and manage the mappings stored with a dataset
    Map(map_cmd::MapArgs),
}

fn report_index_overrides(
    store: &Store,
    vocab_codec: Option<sparkles::builder::VocabCodec>,
    no_patterns: bool,
) {
    let saved = store.index_settings_layer();
    if let (Some(requested), Some(saved)) = (vocab_codec, saved.vocab_codec)
        && requested != saved
    {
        eprintln!(
            "dataset index settings choose vocabulary codec {saved}. The --vocab-codec {requested} flag supplies the default"
        );
    }
    if no_patterns && saved.patterns == Some(true) {
        eprintln!(
            "dataset index settings enable predicate patterns. The --no-patterns flag supplies the default"
        );
    }
}

fn cache_flags(cli: &Cli) -> server_memory::CacheFlags {
    server_memory::CacheFlags {
        memory_profile: cli.memory_profile,
        cache_mb: cli.cache_mb,
        result_cache_mb: cli.result_cache_mb,
        service_cache_mb: cli.service_cache_mb,
        history_cache_mb: cli.history_cache_mb,
        #[cfg(feature = "reasoning")]
        derived_table_cache_mb: cli.derived_table_cache_mb,
    }
}

fn store_opts(cli: &Cli) -> StoreOptions {
    let flags = cache_flags(cli);
    #[cfg(feature = "reasoning")]
    sparkles_reasoner::tables::set_capacity(server_memory::derived_table_cache_bytes(&flags));
    sparkles::vector::set_budget(cli.vector_memory_mb << 20);
    let sizes = server_memory::cache_sizes(&flags);
    sparkles::algo::pool::configure(cli.algo_threads, cli.algo_max_threads_per_call);
    sparkles::algo::cache::set_limit(cli.algo_cache_mb << 20);
    sparkles::algo::pool::set_exact_betweenness_max(cli.algo_exact_betweenness_max);
    auth::set_service_cache_mgmt(cli.service_cache_mgmt);
    StoreOptions {
        cache_bytes: sizes.blocks,
        result_cache_bytes: sizes.results,
        service_cache_bytes: sizes.service,
        service_cache_ttl: std::time::Duration::from_secs(cli.service_cache_ttl),
        service_cache_disk_bytes: cli.service_cache_disk_mb << 20,
        union_default_graph: cli.union_default_graph,
        aggregate_errors: cli
            .aggregate_errors
            .as_deref()
            .map(|m| m.parse().expect("clap admits only the readings"))
            .unwrap_or_default(),
        history_cache_bytes: sizes.history,
        history_max_generations: cli.history_max_generations,
        max_snapshots: cli.max_snapshots,
        max_branches: cli.max_branches,
        max_branch_depth: cli.max_branch_depth,
        max_prefixes: cli.max_prefixes,
        commit_digests: cli.commit_digests,
        wal_prealloc_bytes: cli.wal_prealloc_kb << 10,
        group_commit: {
            let (on, warning) = group_commit_setting(
                cli.no_group_commit,
                std::env::var("SPARKLES_GROUP_COMMIT").ok(),
            );
            if let Some(w) = warning {
                tracing::warn!(target: "sparkles::server", "{w}");
            }
            on
        },
        change_log: !cli.no_change_log,
        change_log_max_bytes: cli.change_log_mb << 20,
        build: sparkles::builder::BuildOptions {
            patterns: !cli.no_patterns,
            pattern_bytes: cli.pattern_memory_mb << 20,
            vocab_codec: cli.vocab_codec,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// `serve --validate NAME[=CONFIG]`
#[cfg(any(feature = "shacl", feature = "shex"))]
fn validate_at_startup(st: &state::AppState, spec: &str) -> Result<()> {
    let line = write_validation::validate_at_startup(st, spec)?;
    tracing::info!(target: "sparkles", "{line}");
    Ok(())
}

#[cfg(not(any(feature = "shacl", feature = "shex")))]
fn validate_at_startup(_: &state::AppState, _: &str) -> Result<()> {
    bail!("built without write-time validation (cargo features \"shacl\" and \"shex\")")
}

/// `serve --text NAME[=CONFIG]`
#[cfg(feature = "text")]
fn enable_text_for(st: &state::AppState, spec: &str) -> Result<()> {
    let (name, cfg) = match spec.split_once('=') {
        Some((n, path)) => (
            n,
            serde_json::from_slice(
                &std::fs::read(path).with_context(|| format!("reading {path}"))?,
            )
            .with_context(|| format!("{path}: invalid full-text configuration"))?,
        ),
        None => (spec, sparkles::text::TextConfig::default()),
    };
    let ds = st
        .get(name.trim_start_matches('/'))
        .with_context(|| format!("--text: no dataset {name}"))?;
    let s = ds.store.enable_text(cfg)?;
    tracing::info!(target: "sparkles", "full-text search on /{name}: {} documents", s.docs);
    Ok(())
}

#[cfg(not(feature = "text"))]
fn enable_text_for(_: &state::AppState, _: &str) -> Result<()> {
    bail!("built without full-text search (cargo feature \"text\")")
}

/// `sparkles log`: read `dataset.json` and `commits.bin` without taking the database lock.
fn print_log(
    loc: &std::path::Path,
    limit: usize,
    before: Option<u64>,
    after: Option<u64>,
    at: Option<&str>,
    format: &str,
) -> Result<()> {
    let Some((id, all)) = sparkles::commit::read_catalog(&loc.join("commits.bin"))? else {
        bail!(
            "{} has no commit catalog (not a database, or not opened by this version yet)",
            loc.display()
        );
    };
    let head = all.last().map_or(0, |c| c.seq);
    let first = all.first().map_or(0, |c| c.seq);
    let notes = sparkles::annotations::read(loc)?;
    // commits a point-in-time read can still see
    let readable = sparkles::history::reconstructable_offline(loc, id).unwrap_or_default();
    let readable_at = |s: u64| readable.iter().any(|&(a, b)| a <= s && s <= b);
    let pick: Vec<_> = if let Some(at) = at {
        let seq = match at {
            "head" => head,
            s => s
                .strip_prefix("commit:")
                .unwrap_or(s)
                .parse()
                .with_context(|| format!("invalid commit reference '{s}'"))?,
        };
        all.iter().filter(|c| c.seq == seq).copied().collect()
    } else if let Some(a) = after {
        all.iter()
            .filter(|c| c.seq > a)
            .take(limit)
            .copied()
            .collect()
    } else {
        let b = before.unwrap_or(u64::MAX);
        all.iter()
            .rev()
            .filter(|c| c.seq < b)
            .take(limit)
            .copied()
            .collect()
    };
    if format == "json" {
        let doc = serde_json::json!({
            "datasetId": id,
            "head": head,
            "firstRetained": first,
            "complete": true,
            "reconstructable": readable
                .iter()
                .map(|(a, b)| serde_json::json!({ "from": a, "to": b }))
                .collect::<Vec<_>>(),
            "commits": pick
                .iter()
                .map(|c| sparkles::commit::AnnotatedCommit {
                    commit: c,
                    annotation: notes.get(&c.seq),
                })
                .collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    println!("dataset {id}  head {head}  (* readable with --at)");
    println!(
        "{:>7}  {:<24}  {:<12} {:>10} {:>10} {:>12}  generation  message",
        "seq", "timestamp", "kind", "+inserted", "-deleted", "quads"
    );
    for c in pick {
        let approx = if c.exact { "" } else { "~" };
        let message = notes
            .get(&c.seq)
            .and_then(|a| a.message.as_deref())
            .map(|m| format!("  {m}"))
            .unwrap_or_default();
        // a write that bypassed the dataset's write-time validation
        let message = if c.unvalidated {
            format!("  [unvalidated]{message}")
        } else {
            message
        };
        let line = format!(
            "{:>6}{}  {:<24}  {:<12} {:>10} {:>10} {:>12}  {:<10}{message}",
            c.seq,
            if readable_at(c.seq) { "*" } else { " " },
            c.timestamp(),
            c.kind.name(),
            format!("{}{approx}", c.inserted),
            format!("{}{approx}", c.deleted),
            c.quads,
            c.generation_name()
        );
        println!("{}", line.trim_end());
    }
    Ok(())
}

/// Run the `sparkles` CLI and server entrypoint.
///
/// # Safety
///
/// When the `embed-local` feature is enabled, this function calls
/// `sparkles_embed::confine_candle_threads()`, which mutates process environment variables
/// (`CANDLE_NUM_THREADS` and, on Linux, `CANDLE_CPU_MASK`). Call it only during
/// single-threaded process startup, before any other thread exists that could read or
/// write the process environment.
pub unsafe fn main() -> Result<ExitCode> {
    // a PDF or Office conversion child of a server (spec C18 §7.1.1), before anything
    // else of the binary starts
    #[cfg(any(feature = "pdf", feature = "office"))]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() == Some(std::ffi::OsStr::new(ingest::isolate::CHILD_ARG)) {
            std::process::exit(ingest::isolate::child_main(args.collect()));
        }
        ingest::isolate::enable();
    }
    // Candle's kernels run on the embedding pools only (spec F12 §4.5)
    #[cfg(feature = "embed-local")]
    // SAFETY: the caller guarantees that `main` runs during single-threaded process
    // startup, before any other thread exists to read or write the environment
    unsafe {
        sparkles_embed::confine_candle_threads()
    };
    run().map_err(rejected_exit)
}

/// A write rejected by write-time validation exits with status 3, its findings on stderr.
fn rejected_exit(e: anyhow::Error) -> anyhow::Error {
    if let Some(sparkles::Error::Rejected(r)) = e.downcast_ref::<sparkles::Error>() {
        eprintln!("{r}");
        if r.summary.guards.is_empty() {
            print_validation_findings(&r.summary);
        } else {
            for section in &r.summary.guards {
                eprintln!("{} ({}):", section.language.title(), section.status.name());
                if let Some(error) = &section.shapes_error {
                    eprintln!("  {error}");
                }
                print_validation_findings(section);
            }
        }
        std::process::exit(3);
    }
    e
}

fn print_validation_findings(s: &sparkles::guard::ValidationSummary) {
    for res in s.results.iter().take(10) {
        let t = |k: &str| res[k]["value"].as_str().unwrap_or("").to_string();
        if s.language == sparkles::guard::GuardLanguage::Shex {
            // a ShEx result: node, shape (or START) and the first failure
            let shape = match res["shape"]["type"].as_str() {
                Some("start") => "START".to_string(),
                _ => t("shape"),
            };
            let reason = res["reason"].as_str().unwrap_or("");
            eprintln!("  {} @ {shape}: {reason}", t("node"));
            continue;
        }
        let msg = res["messages"][0].as_str().unwrap_or("");
        eprintln!(
            "  {} at {}{}",
            t("sourceConstraintComponent")
                .rsplit('#')
                .next()
                .unwrap_or(""),
            t("focusNode"),
            if msg.is_empty() {
                String::new()
            } else {
                format!(": {msg}")
            }
        );
    }
    if s.blocking > 10 {
        eprintln!("  … {} more", s.blocking - 10);
    }
}

/// The input graphs that `sparkles infer` was given, or `None` when it was given none of
/// the input options and the recorded inputs apply.
#[cfg(feature = "reasoning")]
fn cli_inputs(
    data_graphs: &[String],
    ontology_graphs: &[String],
    imports: Option<&str>,
    location_mapping: Option<&std::path::Path>,
) -> Result<Option<sparkles_reasoner::Inputs>> {
    if data_graphs.is_empty()
        && ontology_graphs.is_empty()
        && imports.is_none()
        && location_mapping.is_none()
    {
        return Ok(None);
    }
    let graphs = |v: &[String]| {
        v.iter()
            .map(|g| sparkles_reasoner::GraphRef::parse(g))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| anyhow::anyhow!(e))
    };
    let mut i = sparkles_reasoner::Inputs::default();
    if !data_graphs.is_empty() {
        i.data_graphs = graphs(data_graphs)?;
    }
    i.ontology_graphs = graphs(ontology_graphs)?;
    if let Some(m) = imports {
        i.imports = m.parse().map_err(|e: String| anyhow::anyhow!(e))?;
    }
    if let Some(f) = location_mapping {
        let (format, _) = sparkles::io::format_for_path(f)
            .with_context(|| format!("{}: unknown RDF format", f.display()))?;
        i.location_mapping =
            sparkles_reasoner::LocationMapping::from_jena(&std::fs::read(f)?, format)?;
    }
    Ok(Some(i))
}

/// ` · validation passed in 14 ms`: the write-time validation of a CLI write, for its
/// summary line (empty when the database is not validated).
/// A limit of inferred triples from the command line, where 0 means none.
fn no_limit_if_zero(n: usize) -> usize {
    if n == 0 { usize::MAX } else { n }
}

fn validation_note(v: Option<&sparkles::guard::ValidationSummary>) -> String {
    use sparkles::guard::{GuardStatus, Strategy};
    match v {
        None => String::new(),
        Some(v) if v.strategy == Strategy::None => format!(" · validation {}", v.status.name()),
        Some(v) if v.status == GuardStatus::Warned => format!(
            " · validation warned: {} blocking of {} results in {} ms",
            v.blocking, v.total, v.millis
        ),
        Some(v) => format!(" · validation {} in {} ms", v.status.name(), v.millis),
    }
}

/// The `sparkles stats` line of a validated database:
/// `reject · 2 shape graphs · 20 shapes · last full 164 ms`.
fn validation_stats(store: &Store) -> Option<String> {
    match sparkles::guard::config::config_language(store.root()?) {
        Ok(None) => return None,
        Ok(Some(_)) => {}
        Err(e) => return Some(format!("cannot be loaded: {e:#}")),
    }
    Some(match write_validation::install(store) {
        Ok(Some(v)) => v.stats_line(),
        Ok(None) => "off".to_string(),
        Err(e) => format!("cannot be loaded: {e:#}"),
    })
}

/// Open a database for a CLI write, with its write-time validation installed (unless
/// `--no-validate`, which skips it and says so).
fn open_for_write(
    loc: &std::path::Path,
    opts: StoreOptions,
    no_validate: bool,
) -> Result<branch_cmd::Db> {
    open_local_write(opts, no_validate, |opts| branch_cmd::open_db(loc, opts))
}

fn open_local_write(
    mut opts: StoreOptions,
    no_validate: bool,
    open: impl FnOnce(StoreOptions) -> Result<branch_cmd::Db>,
) -> Result<branch_cmd::Db> {
    if no_validate {
        opts.unvalidated_writes = true;
    }
    let store = open(opts)?;
    if no_validate {
        if store.guard_required() {
            eprintln!("warning: --no-validate: write-time validation is skipped");
        }
        return Ok(store);
    }
    write_validation::install(&store)?;
    Ok(store)
}

fn run() -> Result<ExitCode> {
    let mut command = Cli::command();
    let mut matches = command.get_matches_mut();
    #[cfg(any(feature = "shacl", feature = "shex"))]
    let settings_server_explicit = {
        use clap::parser::ValueSource;

        // Settings keeps its inherited server option and environment default. Only
        // an explicitly selected server conflicts with a local validation command.
        matches
            .subcommand_matches("settings")
            .is_some_and(|m| m.value_source("server") == Some(ValueSource::CommandLine))
    };
    #[cfg(feature = "auth")]
    let remote_query_flags = matches
        .subcommand_matches("query")
        .map(cli_target::RemoteQueryFlags::from_matches)
        .unwrap_or_default();
    let cli = Cli::from_arg_matches_mut(&mut matches)
        .unwrap_or_else(|err| err.format(&mut command).exit());
    let update_target = match &cli.cmd {
        Cmd::Update(args) => Some(args.resolve(cli.branch.as_deref(), cli.commit_digests)?),
        _ => None,
    };
    branch_cmd::set_branch(cli.branch.clone());
    // the declared prefixes count against it too (spec C20 §4)
    settings::prefixes::set_max(cli.max_prefixes);
    // The commands that work on a branch of a database.
    let branch_capable = matches!(
        &cli.cmd,
        Cmd::Query { .. }
            | Cmd::Update(_)
            | Cmd::Load { .. }
            | Cmd::Dump(_)
            | Cmd::Log { .. }
            | Cmd::Diff { .. }
            | Cmd::Snapshot { .. }
            | Cmd::Compact { .. }
            | Cmd::Stats { .. }
            | Cmd::Clone { .. }
            | Cmd::Patch(_)
            | Cmd::Revert(_)
            | Cmd::CherryPick(_)
            | Cmd::Git {
                cmd: git_cmd::GitCmd::Export { .. } | git_cmd::GitCmd::WriteTree { .. },
            }
    );
    #[cfg(feature = "backup")]
    let branch_capable = branch_capable
        || matches!(
            &cli.cmd,
            Cmd::Backup {
                cmd: Some(backup_cmd::BackupCmd::Create { .. }),
                ..
            }
        );
    if branch_cmd::branch().is_some() && !branch_capable {
        bail!("this command does not take --branch");
    }
    // bulk loads merge a file per batch, and a server holds the files of every dataset
    sparkles::disk::raise_open_file_limit();
    // progress logging for long-running commands, quiet output for query tools
    let default_filter = match cli.cmd {
        Cmd::Serve { .. } | Cmd::Load { .. } | Cmd::Compact { .. } => {
            "sparkles=info,sparkles_server=info,tower_http=warn"
        }
        Cmd::Dataset { .. } | Cmd::Branch { .. } => "warn,sparkles::audit=info",
        _ => "warn",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| default_filter.into());
    let otel_settings = match &cli.cmd {
        Cmd::Serve {
            otel,
            otel_query_text,
            otel_plan_spans,
            otel_logs,
            metrics_max_datasets,
            ..
        } => otel::Settings {
            enabled: *otel,
            query_text: *otel_query_text,
            plan_spans: *otel_plan_spans,
            logs: *otel_logs,
            metrics_max_datasets: *metrics_max_datasets,
        },
        _ => otel::Settings::default(),
    };
    let otel_guard = otel::init(&otel_settings)?;
    {
        use tracing_subscriber::prelude::*;
        let fmt = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
        let fmt = match cli.log_format {
            LogFormat::Text => fmt.boxed(),
            LogFormat::Json => fmt
                .json()
                .with_current_span(true)
                .with_span_list(false)
                .boxed(),
        };
        let base = tracing_subscriber::registry().with(filter).with(fmt);
        // not `.with(Option)`: a `None` layer reports OFF and would silence the others
        match otel_guard.layers() {
            Some(otel) => base.with(otel).init(),
            None => base.init(),
        }
    }
    if let Some(d) = otel::describe(&otel_guard) {
        tracing::info!(target: "sparkles", "{d}");
    }
    if let Some(path) = &cli.geo_crs {
        geo::register_crs_file(path)?;
    }
    let opts = store_opts(&cli);
    if let Cmd::Update(args) = cli.cmd {
        return args.run(
            update_target.expect("the update target was resolved"),
            opts,
            cli.no_validate,
            cli.aggregate_errors.as_deref(),
        );
    }
    run_command(
        cli,
        opts,
        otel_guard,
        #[cfg(any(feature = "shacl", feature = "shex"))]
        settings_server_explicit,
        #[cfg(feature = "auth")]
        remote_query_flags,
    )
    .map(|()| ExitCode::SUCCESS)
}

fn run_command(
    cli: Cli,
    opts: StoreOptions,
    otel_guard: otel::Guard,
    #[cfg(any(feature = "shacl", feature = "shex"))] settings_server_explicit: bool,
    #[cfg(feature = "auth")] remote_query_flags: cli_target::RemoteQueryFlags,
) -> Result<()> {
    let cli_memory_profile = cli.memory_profile;
    let flags = cache_flags(&cli);
    let cli_cache_sizes = server_memory::cache_sizes(&flags);
    let cli_derived_table_cache_bytes = server_memory::derived_table_cache_bytes(&flags);
    let no_validate = cli.no_validate;
    match cli.cmd {
        Cmd::Serve {
            data,
            host,
            port,
            mut mem,
            mut loc,
            fuseki_config,
            timeout,
            max_timeout,
            default_execution,
            mut read_only,
            no_service,
            embedding_secret,
            no_embedding,
            outbound,
            models,
            model_store,
            settings,
            secrets_key,
            #[cfg(feature = "mcp")]
            ingest,
            ask_history_days,
            load_dir,
            git_sync_root,
            idle_release_ms,
            no_warm_up,
            no_code_prefault,
            prewarm,
            prewarm_interval,
            mut text,
            mut geo,
            validate,
            mut rdfs,
            query_reasoning,
            geo_mb,
            geo_op_vertices,
            no_geo_rewrite,
            map_style_url,
            schema_max_entries,
            schema_statistics_above,
            #[cfg(feature = "graphql")]
            graphql,
            shex_imports,
            gsp_direct_naming,
            no_access_log,
            no_metrics,
            metrics_max_datasets,
            mut metrics_fuseki_names,
            metrics_addr,
            query_memory_mb,
            total_query_memory_mb,
            query_admission_wait,
            spill,
            spill_dir,
            spill_max_mb,
            query_spill_mb,
            max_result_mb,
            max_export_mb,
            max_rows,
            max_rows_produced,
            update_timeout,
            allow_unvalidated_writes,
            mut auto_reason,
            auto_reason_max_delay,
            reason_cache_triples,
            max_live_queries,
            max_live_queries_per_principal,
            view_pass_timeout,
            views_memory,
            reason_threads,
            reason_max_inferred,
            reason_max_derived,
            http_compression,
            stream_idle_timeout,
            stream_transfer_timeout,
            http_compression_level,
            http_compression_algorithms,
            max_decompressed_mb,
            max_query_body_mb,
            max_update_body_mb,
            max_admin_body_mb,
            max_upload_mb,
            min_free_disk_mb,
            max_tasks,
            max_clones,
            auto_compact,
            max_mem_dataset_mb,
            max_dataset_mb,
            shutdown_grace,
            ready_ignore_failed,
            license_policy,
            require_all_datasets,
            open_threads,
            request_cpus,
            mut auth_config,
            #[cfg(feature = "backup")]
            backup_config,
            #[cfg(feature = "backup")]
            backup_max_tasks,
            unix_socket,
            watch_config,
            tls_cert,
            tls_key,
            tls_client_ca,
            peer_roster_file,
            replica_of,
            replicate,
            replication_token_file,
            replication_config,
            min_commit_wait,
            replication_hold_ttl,
            replication_capture_ttl,
            replication_max_captures,
            allow_open_network,
            cors_origin,
            public_host,
            rate_limit,
            rate_limit_config,
            rate_limit_trusted_proxy,
            rate_limit_trusted_proxy_header,
            #[cfg(feature = "fmt")]
            format_endpoint,
            #[cfg(feature = "fmt")]
            format_max_mb,
            #[cfg(feature = "fmt")]
            format_timeout,
            #[cfg(feature = "mcp")]
            mcp,
            text_dicts,
            ..
        } => {
            #[cfg(feature = "text-cjk-dict")]
            sparkles::text::dict::set_dir(text_dicts.unwrap_or_else(|| data.join("text-dicts")));
            #[cfg(not(feature = "text-cjk-dict"))]
            let _ = text_dicts;
            // a Fuseki configuration adds datasets, settings and access rules; the flags
            // given on the command line win
            let mut fuseki = None;
            let mut config_direct: Vec<String> = Vec::new();
            let (mut timeout, mut update_timeout) = (timeout, update_timeout);
            if let Some(path) = &fuseki_config {
                let f = fuseki_config::for_serve(path, &data, auth_config.is_some())?;
                mem.extend(f.mem.iter().cloned());
                loc.extend(f.loc.iter().cloned());
                text.extend(f.text.iter().cloned());
                geo.extend(f.geo.iter().cloned());
                rdfs.extend(f.rdfs.iter().cloned());
                timeout = timeout.or(f.timeout);
                update_timeout = update_timeout.or(f.update_timeout);
                read_only |= f.read_only;
                config_direct = f.gsp_direct_naming.clone();
                metrics_fuseki_names |= f.metrics_fuseki_names && !no_metrics;
                if auth_config.is_none() {
                    auth_config = f.auth_config.clone();
                }
                if f.auto_reason && auto_reason.is_none() {
                    auto_reason = Some(5.0);
                }
                fuseki = Some(f);
            }
            let timeout = timeout.unwrap_or(60.0);
            let update_timeout = update_timeout.unwrap_or(0.0);
            // an open server on the network, or a bad auth configuration, stops the
            // server before anything else
            exposure::check(
                &host,
                unix_socket.is_some(),
                auth_config.is_some(),
                allow_open_network,
            )?;
            if let Some(addr) = &metrics_addr {
                exposure::check_metrics_addr(addr, auth_config.is_some(), allow_open_network)?;
            }
            if tls_cert.is_some() && unix_socket.is_some() {
                bail!("--tls-cert applies to the TCP listener, not to --unix-socket");
            }
            // a certificate that does not load stops the server before it binds
            #[cfg(feature = "tls")]
            let certs = match (&tls_cert, &tls_key) {
                (Some(c), Some(k)) => Some(tls::Certs::open(c, k)?),
                _ => None,
            };
            #[cfg(not(feature = "tls"))]
            if tls_cert.is_some() || tls_key.is_some() {
                bail!("--tls-cert: built without native TLS (cargo feature \"tls\")");
            }
            let bound = if unix_socket.is_some() { "unix" } else { &host };
            let auth = auth::load(auth_config.as_deref(), &data, bound, tls_cert.is_some())?;
            if let Some(o) = cors_origin.iter().find(|o| !exposure::valid_origin(o)) {
                bail!("--cors-origin '{o}': expected scheme://host[:port]");
            }
            let hosts = exposure::Hosts::new(bound, &public_host)?;
            // commits keep the disk reserve; in-memory datasets stay within their limit
            let mut opts = opts;
            if fuseki.as_ref().is_some_and(|f| f.union_default_graph) {
                opts.union_default_graph = true;
            }
            // the configuration's reading of errors in aggregates, unless the flag names one
            if cli.aggregate_errors.is_none()
                && let Some(m) = fuseki.as_ref().and_then(|f| f.aggregate_errors)
            {
                opts.aggregate_errors = m;
            }
            opts.min_free_disk_bytes = (min_free_disk_mb > 0).then_some(min_free_disk_mb << 20);
            opts.max_memory_bytes = (max_mem_dataset_mb > 0).then_some(max_mem_dataset_mb << 20);
            // persistent datasets without a quota of their own get this one
            opts.max_disk_bytes = (max_dataset_mb > 0).then_some(max_dataset_mb << 20);
            if !(shutdown_grace.is_finite() && shutdown_grace >= 0.0) {
                bail!("--shutdown-grace expects a number of seconds");
            }
            opts.geo_budget_bytes = geo_mb << 20;
            opts.geo_op_vertices = geo_op_vertices;
            opts.geo_query_rewrite = !no_geo_rewrite;
            // a read-only server writes no index files (it still reads good ones)
            opts.geo_files = !read_only;
            opts.service_cache_files = !read_only;
            opts.replication_hold_ttl_ms = replication_hold_ttl
                .unwrap_or(replication::config::DEFAULT_HOLD_TTL)
                .as_millis()
                .min(u64::MAX as u128) as u64;
            if let Some(url) = &map_style_url {
                ui::map_style_origin(url)?;
            }
            // the files `--watch-config` reloads on change, taken before they move
            let watched: Vec<PathBuf> = if watch_config {
                let mut v: Vec<PathBuf> = [&settings, &models.model_config, &auth_config]
                    .into_iter()
                    .flatten()
                    .cloned()
                    .collect();
                #[cfg(feature = "backup")]
                v.extend(backup_config.clone());
                v.extend(rate_limit_config.clone());
                v
            } else {
                Vec::new()
            };
            let caches = cli_cache_sizes;
            let pool_bytes = server_memory::pool_capacity(
                total_query_memory_mb,
                cli_memory_profile,
                &caches,
                cli_derived_table_cache_bytes,
            );
            if !(query_admission_wait.is_finite() && query_admission_wait >= 0.0) {
                bail!("--query-admission-wait must be a number of seconds, 0 or more");
            }
            tracing::info!(target: "sparkles",
                "memory profile {}: block cache {} MiB, result cache {} MiB, derived table cache {} MiB, SERVICE cache {} MiB, history cache {} MiB, query budget {} MiB, query pool {}",
                cli_memory_profile.name(),
                caches.blocks >> 20,
                caches.results >> 20,
                cli_derived_table_cache_bytes >> 20,
                caches.service >> 20,
                caches.history >> 20,
                query_memory_mb.unwrap_or_else(|| cli_memory_profile.query_memory_mb()),
                pool_bytes.map_or("off".to_string(), |b| format!("{} MiB", b >> 20)),
            );
            // the registered persistent datasets open after the listener is bound
            let (mut st, pending) = state::AppState::deferred(
                &data,
                opts,
                Duration::from_secs_f64(timeout),
                pool_bytes,
            )?;
            st.ready_ignore_failed = ready_ignore_failed;
            st.license_policy = license_policy;
            st.admission.profile = cli_memory_profile;
            st.admission.wait = Duration::from_secs_f64(query_admission_wait);
            let mode = spill.unwrap_or(SpillMode::On);
            if mode != SpillMode::Off {
                let dir = spill_dir.unwrap_or_else(|| data.join(".spill"));
                match open_spill(
                    &dir,
                    spill_max_mb,
                    query_spill_mb,
                    min_free_disk_mb,
                    mode == SpillMode::Encrypted,
                ) {
                    Ok(opened) => st.spill = Some(opened),
                    // Only a directory that cannot be used, not a bad flag, is passed over.
                    Err(e) if spill.is_none() && e.to_string().starts_with("--spill:") => {
                        tracing::warn!(target: "sparkles",
                            "{e:#}; running without spill, so queries that outgrow their \
                             memory budget fail (give --spill-dir a usable directory, or \
                             --spill off)"
                        );
                    }
                    Err(e) => return Err(e),
                }
            }
            st.auth = auth;
            let rep_cfg = replication::config::ReplicationConfig::from_cli(
                &replication::config::ReplicationCliArgs {
                    replica_of,
                    replicate,
                    token_file: replication_token_file,
                    config_file: replication_config,
                    peer_roster_file: peer_roster_file.clone(),
                    min_commit_wait_secs: min_commit_wait,
                    hold_ttl: replication_hold_ttl,
                    capture_ttl: replication_capture_ttl,
                    max_captures: replication_max_captures,
                },
            )?;
            let peer_roster = if let Some(path) = &peer_roster_file {
                replication::config::PeerRoster::open(path)?
            } else {
                replication::config::PeerRoster::from_peers(rep_cfg.peers.clone(), None)?
            };
            let peer_auth_enforced =
                tls_client_ca.is_some() || peer_roster_file.is_some() || !rep_cfg.peers.is_empty();
            let rep_mgr = replication::ReplicationManager::new(rep_cfg, peer_roster);
            rep_mgr.set_peer_auth_enforced(peer_auth_enforced);
            let auth_bytes = auth_config.as_deref().and_then(|p| std::fs::read(p).ok());
            rep_mgr.set_auth_policy_digest(auth_bytes.as_deref());
            st.replication = rep_mgr;
            st.cors_origins = cors_origin;
            st.hosts = hosts;
            st.map_style_url = map_style_url;
            if let Some(w) = auth::proxy_host_warning(&st, !public_host.is_empty()) {
                tracing::warn!(target: "sparkles", "{w}");
            }
            #[cfg(feature = "backup")]
            {
                let mut b = backup::BackupState::new(&data, backup_config, backup_max_tasks)?;
                if let Some(f) = &auth_config {
                    b.forbid_config_dir(f);
                }
                st.catalog.share_repositories(b.registry.clone())?;
                st.backup = Some(Arc::new(b));
            }
            st.read_only = read_only;
            st.allow_service = !no_service;
            st.outbound = outbound.policy()?;
            // embedding requests go through the same outbound policy
            // the model store and the providers of the model configuration, which a vector
            // index may name instead of a URL (spec F12)
            let local_models = Arc::new(model_store::LocalModels::new(
                model_store
                    .models_dir
                    .clone()
                    .unwrap_or_else(|| data.join("models")),
                model_store.models_download,
                st.outbound.clone(),
            ));
            let providers = Arc::new(model_store::ServerProviders::new(local_models.clone()));
            st.local_models = Some(local_models);
            sparkles::vector::embed::set_environment(sparkles::vector::embed::Environment {
                enabled: !no_embedding,
                outbound: st.outbound.clone(),
                secrets: vector_cmd::parse_secrets(&embedding_secret)?,
                providers: Some(providers.clone()),
            });
            st.file_loads = outbound::file_loads(load_dir.as_deref(), &data)?;
            if let Some(dir) = &git_sync_root {
                let canonical = std::fs::canonicalize(dir)
                    .with_context(|| format!("--git-sync-root {}", dir.display()))?;
                if !canonical.is_dir() {
                    bail!("--git-sync-root {} is not a directory", dir.display());
                }
                st.git_sync.set_root(Some(canonical));
            }
            // the model configuration is the `models` settings kind (spec C19 §11): the
            // declared --model-config, the runtime layer of the data directory and the
            // locks of the settings file
            st.settings.server.sealing =
                settings::secrets::Sealing::start(secrets_key.as_deref(), &data)?;
            settings::server::start(&mut st, settings.as_deref(), &models)?;
            #[cfg(feature = "mcp")]
            {
                ingest::set_runtime(&mut st, ingest::Runtime::new(&ingest));
            }
            Arc::get_mut(&mut st.asks)
                .expect("unique asks during startup")
                .history_days = ask_history_days;
            st.schema_max_entries = schema_max_entries;
            st.schema_statistics_above = schema_statistics_above.0;
            #[cfg(feature = "shex")]
            {
                st.shex_import_limits = shex_imports.limits()?;
            }
            #[cfg(not(feature = "shex"))]
            let _ = shex_imports;
            #[cfg(feature = "graphql")]
            {
                st.graphql_limits = graphql.limits();
            }
            st.gsp_direct_naming =
                state::GspDirectNaming::layered(&config_direct, &gsp_direct_naming)
                    .map_err(|e| anyhow::anyhow!(e))?;
            st.allow_unvalidated_writes = allow_unvalidated_writes;
            st.stream_idle_timeout = stream_idle_timeout;
            st.stream_transfer_timeout = stream_transfer_timeout;
            st.http_compression = compress::HttpCompression::parse(
                &http_compression,
                &http_compression_level,
                &http_compression_algorithms,
            )?;
            st.access_log = !no_access_log;
            st.metrics = obs::Metrics::new(!no_metrics, metrics_max_datasets);
            st.metrics.fuseki_names = metrics_fuseki_names;
            st.default_execution = sparkles::sparql::ExecutionMode::parse(&default_execution)
                .unwrap_or(sparkles::sparql::ExecutionMode::Auto);
            st.task_queue.set_max(max_tasks);
            st.task_queue.set_kind_max("clone", max_clones);
            st.compaction = auto_compact.state()?;
            let mib = |m: u64| (m > 0).then_some(m << 20);
            st.limits = state::Limits {
                query_memory_bytes: mib(
                    query_memory_mb.unwrap_or_else(|| cli_memory_profile.query_memory_mb())
                ),
                max_result_bytes: mib(max_result_mb),
                max_export_bytes: mib(max_export_mb),
                max_rows,
                max_rows_produced: (max_rows_produced > 0).then_some(max_rows_produced),
                max_dataset_bytes: mib(max_dataset_mb),
                update_timeout: (update_timeout.is_finite() && update_timeout > 0.0)
                    .then(|| Duration::from_secs_f64(update_timeout)),
                max_decompressed_bytes: mib(max_decompressed_mb),
                max_query_body_bytes: mib(max_query_body_mb),
                max_update_body_bytes: mib(max_update_body_mb),
                max_admin_body_bytes: mib(max_admin_body_mb),
                max_upload_bytes: mib(max_upload_mb),
                min_free_disk_bytes: mib(min_free_disk_mb),
                max_timeout: (max_timeout.is_finite() && max_timeout > 0.0)
                    .then(|| Duration::from_secs_f64(max_timeout)),
                max_timeline_commits: state::Limits::default().max_timeline_commits,
                query_spill_bytes: mib(query_spill_mb),
            };
            #[cfg(feature = "fmt")]
            {
                if !(format_timeout.is_finite() && format_timeout > 0.0) {
                    bail!("--format-timeout expects a positive number of seconds");
                }
                st.format = state::FormatConf {
                    endpoint: format_endpoint,
                    max_bytes: mib(format_max_mb),
                    timeout: Duration::from_secs_f64(format_timeout),
                    ..Default::default()
                };
            }
            // after the limits: MCP calls stay within them
            #[cfg(feature = "mcp")]
            {
                mcp::http::set_conf(&st, mcp.conf(&st)?.map(Arc::new))?;
            }
            if let Some(max) = st.limits.max_timeout
                && (st.default_timeout > max || st.limits.update_timeout.is_some_and(|u| u > max))
            {
                tracing::warn!(target: "sparkles",
                    "--max-timeout {}s is below --timeout or --update-timeout: requests may still ask for those",
                    max.as_secs_f64()
                );
            }
            st.reason_cache_triples = reason_cache_triples;
            if !(view_pass_timeout.is_finite() && view_pass_timeout > 0.0) {
                anyhow::bail!("--view-pass-timeout must be a positive number of seconds");
            }
            st.views_options = sparkles::incr::RuntimeOptions {
                max_live: max_live_queries,
                max_live_per_principal: max_live_queries_per_principal,
                pass_timeout: Duration::from_secs_f64(view_pass_timeout),
                views_memory: views_memory.map(|m| m << 20),
                ..Default::default()
            };
            for (_, ds) in st.open_datasets() {
                ds.views.set_options(st.views_options.clone());
            }
            st.reason_max_inferred = no_limit_if_zero(reason_max_inferred);
            st.reason_max_derived = no_limit_if_zero(reason_max_derived);
            #[cfg(feature = "reasoning")]
            sparkles::reasoning::set_reason_threads(
                reason_threads.unwrap_or_else(sparkles::reasoning::default_reason_threads),
            )?;
            #[cfg(not(feature = "reasoning"))]
            let _ = reason_threads;
            if let Some(secs) = auto_reason {
                if !cfg!(feature = "reasoning") {
                    bail!("--auto-reason: built without the `reasoning` feature");
                }
                if !(secs.is_finite() && secs >= 0.0) {
                    bail!("--auto-reason expects a number of seconds");
                }
                let max = auto_reason_max_delay
                    .filter(|m| m.is_finite() && *m >= 0.0)
                    .map(Duration::from_secs_f64);
                st.auto_reason = Some(reasoning::AutoReason::new(
                    Duration::from_secs_f64(secs),
                    max,
                ));
            } else if cfg!(feature = "reasoning") {
                st.auto_reason = Some(reasoning::AutoReason::per_dataset());
            }
            let limit_sources = ratelimit::Sources {
                file: rate_limit_config,
                flags: rate_limit,
                trusted_proxies: rate_limit_trusted_proxy,
                trusted_proxy_header: rate_limit_trusted_proxy_header,
                // with auth, the pre-authentication limit is on by default
                auth: st.auth.is_some(),
            };
            let limit_cfg = limit_sources.load()?;
            for w in ratelimit::client_warnings(
                limit_cfg.as_ref(),
                st.auth.is_some(),
                unix_socket.is_some(),
                exposure::loopback(&host),
            ) {
                tracing::warn!(target: "sparkles", "{w}");
            }
            let requests_limited = exposure::requests_limited(limit_cfg.as_ref());
            if let Some(cfg) = limit_cfg {
                // signed-in callers are limited per principal, others per address
                st.rate_limit = Some(Arc::new(
                    ratelimit::RateLimiter::new(&cfg)
                        .map_err(anyhow::Error::msg)?
                        .with_keyer(Arc::new(auth::PrincipalKeyer)),
                ));
            }
            for w in exposure::warnings(
                &host,
                unix_socket.is_some(),
                st.auth.is_some(),
                requests_limited,
            ) {
                tracing::warn!(target: "sparkles", "{w}");
            }
            let st = Arc::new(st);
            providers.attach(&st);
            otel::register_metrics(&st);
            #[cfg(feature = "reasoning")]
            if st.read_only {
                if st.auto_reason.is_some() {
                    tracing::warn!(target: "sparkles", "--auto-reason has no effect on a read-only server");
                }
            } else {
                // the loop also serves datasets that enable automatic runs themselves
                reasoning::spawn_auto_reason(st.clone());
            }
            if !st.read_only {
                compaction::spawn(st.clone());
                // the embedding workers of datasets whose vector indexes compute vectors
                vector::spawn_embedders(st.clone());
            }
            // Before the listener accepts a request: the datasets of --mem, --loc and
            // --fuseki-config, which startup attaches after the registered ones open, and
            // the datasets that startup configures answer as opening until startup has
            // finished, and the catalog refuses the attached names to everyone else.
            {
                let mut attach: Vec<(String, state::DbType)> = mem
                    .iter()
                    .map(|m| (m.trim_start_matches('/').to_string(), state::DbType::Mem))
                    .collect();
                for l in &loc {
                    let (name, _) = l.split_once('=').context("--loc expects NAME=PATH")?;
                    attach.push((
                        name.trim_start_matches('/').to_string(),
                        state::DbType::Persistent,
                    ));
                }
                let configured: Vec<String> = text
                    .iter()
                    .chain(&geo)
                    .chain(&validate)
                    .chain(&rdfs)
                    .map(|s| startup::step_dataset(s).to_string())
                    .collect();
                startup::hold(&st, &attach, &configured)?;
            }
            let after_open = move |st: &Arc<state::AppState>,
                                   stop: &startup::StopFlag|
                  -> Result<()> {
                // a shutdown starts no further step: `stop.check()` before each
                for m in mem {
                    stop.check()?;
                    st.attach_expected(m.trim_start_matches('/'), state::DbType::Mem, None)?;
                }
                for l in loc {
                    stop.check()?;
                    let (name, path) = l.split_once('=').context("--loc expects NAME=PATH")?;
                    st.attach_expected(
                        name.trim_start_matches('/'),
                        state::DbType::Persistent,
                        Some(std::path::Path::new(path)),
                    )?;
                }
                // a step for a dataset that failed to open is left out: the dataset is
                // reported failed, and the step runs at a start that opens it
                let open = |flag: &str, spec: &str| {
                    let name = startup::step_dataset(spec);
                    let failed = st.catalog.refusal(name).is_some();
                    if failed {
                        tracing::error!(target: "sparkles", "{flag} {spec}: skipped, /{name} did not open");
                    }
                    !failed
                };
                for t in text.iter().filter(|t| open("--text", t)) {
                    stop.check()?;
                    enable_text_for(st, t)?;
                }
                for g in geo.iter().filter(|g| open("--geo", g)) {
                    stop.check()?;
                    geo::enable_for(st, g)?;
                }
                for v in validate.iter().filter(|v| open("--validate", v)) {
                    stop.check()?;
                    validate_at_startup(st, v)?;
                }
                for r in rdfs.iter().filter(|r| open("--rdfs", r)) {
                    stop.check()?;
                    rdfs::configure(st, r)?;
                }
                for q in query_reasoning
                    .iter()
                    .filter(|q| open("--query-reasoning", q))
                {
                    stop.check()?;
                    reasoning::configure_query(st, q)?;
                }
                if let Some(f) = &fuseki {
                    fuseki_config::start(st, f, stop)?;
                }
                Ok(())
            };
            // Rayon starts its query pool on first use, and every query asks for its size.
            // Started there, the first query paid for reading the cgroup CPU limits and
            // spawning a thread per core, which made a cold point lookup several times
            // slower than the second. Starting the pool here, and waiting until each
            // worker has run once, moves that cost before the server listens.
            // On a hybrid processor request work runs on the performance cores while they
            // can hold it, and the query pool leaves room for it (see `cpus`).
            let hybrid = match request_cpus {
                RequestCpus::Auto => cpus::Hybrid::detect(),
                RequestCpus::All => None,
            };
            let mut pool = rayon::ThreadPoolBuilder::new().thread_name(|i| format!("query-{i}"));
            if let Some(h) = &hybrid
                && std::env::var_os("RAYON_NUM_THREADS").is_none()
            {
                let limit = std::thread::available_parallelism().map_or(1, |n| n.get());
                pool = pool.num_threads(h.query_threads().min(limit));
            }
            let _ = pool.build_global();
            rayon::broadcast(|_| ());
            // the first request would otherwise fault in the code it runs (see `warm`)
            if !no_code_prefault {
                warm::spawn_prefault();
            }
            if let Some(h) = &hybrid {
                let placement = cpus::Placement::new(h, cpus::physical_cores(&h.performance));
                tracing::info!(target: "sparkles",
                    performance = h.performance.len(),
                    efficiency = h.efficiency.len(),
                    query_threads = rayon::current_num_threads(),
                    request_limit = placement.limit(),
                    "hybrid processor: request work runs on the performance cores while at \
                     most request_limit requests are in flight"
                );
                cpus::start(placement);
                // the engine's long-lived threads start with the requests that need them
                sparkles::threads::set_start_hook(cpus::thread_started);
            }
            alloc::start_clock();
            alloc::start_idle_release(Duration::from_millis(idle_release_ms));
            // at least a second, and small enough for an `Instant` deadline
            let prewarm_interval = match Duration::try_from_secs_f64(prewarm_interval) {
                Ok(d) if (1.0..=1e9).contains(&prewarm_interval) => d,
                _ => bail!("--prewarm-interval expects a number of seconds from 1 to 1e9"),
            };
            let mut rt = tokio::runtime::Builder::new_multi_thread();
            rt.thread_stack_size(THREAD_STACK)
                .enable_all()
                .on_thread_start(cpus::thread_started);
            let rt = rt.build()?;
            // Queries run on the runtime's blocking threads, which it also starts on first
            // use. One started here serves a first query that arrives soon after the
            // server is ready, which then does not wait for a thread to be created.
            rt.block_on(async { tokio::task::spawn_blocking(|| ()).await })?;
            // After the datasets open and before the server reports ready, one query that
            // reads no data builds what a first query would build once (see `warm`).
            let after_open = {
                let rt = rt.handle().clone();
                move |st: &Arc<state::AppState>, stop: &startup::StopFlag| -> Result<()> {
                    after_open(st, stop)?;
                    stop.check()?;
                    governance::after_open(st, stop)?;
                    if !no_warm_up {
                        stop.check()?;
                        // the outcome is in the debug log: the server serves either way
                        let _ = warm::warm_up(st, &rt);
                    }
                    Ok(())
                }
            };
            // backup tasks drive the repository engine on this runtime
            #[cfg(feature = "backup")]
            backup::start(&st, rt.handle());
            // GraphRAG refreshes that follow the change feed (C22 §5)
            #[cfg(feature = "mcp")]
            graphrag::refresh::start(&st, rt.handle());
            let grace = Duration::from_secs_f64(shutdown_grace);
            let st_after = st.clone();
            // a startup step that fails after the listener is bound stops the server with
            // its error
            let fatal: Arc<parking_lot::Mutex<Option<anyhow::Error>>> = Default::default();
            let fatal_notify = Arc::new(tokio::sync::Notify::new());
            let fatal_after = fatal.clone();
            let startup_slot: Arc<parking_lot::Mutex<Option<startup::Startup>>> =
                Default::default();
            let startup_after = startup_slot.clone();
            let prewarm_slot: Arc<parking_lot::Mutex<Option<prewarm::Worker>>> = Default::default();
            let prewarm_after = prewarm_slot.clone();
            let mut open_options = startup::Options::default();
            if let Some(n) = open_threads {
                open_options.threads = n as usize;
            }
            open_options.require_all = require_all_datasets;
            // The server runs as a task on a worker thread, not on this thread (which
            // `block_on` would use): the worker that sees a connection arrive accepts it
            // and runs its request itself, instead of waking this thread to accept and
            // then another worker to serve it.
            let serve = async move {
                let addr = if host.parse::<std::net::Ipv6Addr>().is_ok() {
                    format!("[{host}]:{port}")
                } else {
                    format!("{host}:{port}")
                };
                let tcp = match &unix_socket {
                    None => Some(
                        tokio::net::TcpListener::bind(&addr)
                            .await
                            .with_context(|| format!("binding {addr}"))?,
                    ),
                    Some(_) => None,
                };
                // ask history past its retention is deleted once an hour (C18 §6.4)
                assistant::spawn_pruning(st.clone());
                // the lasting conditions of outbound notifications (C21 §6.4)
                notify::events::spawn(st.clone());
                jobs::spawn(&st);
                git_sync::spawn(&st);
                watches::spawn(&st);
                // scheduled consolidation and retention of agent memory (C18 §8.3, §8.4)
                #[cfg(feature = "mcp")]
                ingest::maintain::spawn_schedule(st.clone());
                // the metrics listener ends with the runtime, after the main one
                if let Some(maddr) = &metrics_addr {
                    let l = tokio::net::TcpListener::bind(maddr)
                        .await
                        .with_context(|| format!("binding --metrics-addr {maddr}"))?;
                    let bound = if maddr
                        .rsplit_once(':')
                        .is_some_and(|(_, port)| port.parse::<u16>() == Ok(0))
                    {
                        l.local_addr()
                            .context("reading the metrics listener address")?
                            .to_string()
                    } else {
                        maddr.clone()
                    };
                    tracing::info!(target: "sparkles", "metrics at http://{bound}/$/metrics");
                    let service = obs::metrics_router(st.clone())
                        .into_make_service_with_connect_info::<auth::Peer>();
                    tokio::spawn(async move {
                        if let Err(e) = axum::serve(l, service).await {
                            tracing::error!(target: "sparkles", "metrics listener failed: {e}");
                        }
                    });
                }
                #[cfg(unix)]
                let unix = match &unix_socket {
                    Some(path) => Some(bind_unix(path)?),
                    None => None,
                };
                #[cfg(not(unix))]
                if unix_socket.is_some() {
                    bail!("--unix-socket needs a Unix platform");
                }
                let scheme = if tls_cert.is_some() { "https" } else { "http" };
                let addr = if let Some(listener) = &tcp {
                    // Recognise SERVICE calls to the actual socket address.
                    let bound = listener
                        .local_addr()
                        .context("reading the listener address")?;
                    let _ = st.listener.set(http::self_service::Listener {
                        scheme,
                        ip: bound.ip(),
                        port: bound.port(),
                    });
                    if port == 0 { bound.to_string() } else { addr }
                } else {
                    addr
                };
                let listening = match &unix_socket {
                    Some(path) => format!("unix:{}", path.display()),
                    None => format!("{scheme}://{addr}/"),
                };
                tracing::info!(target: "sparkles",
                    "Sparkles {} listening on {listening} (UI at /ui/), opening {} datasets",
                    env!("CARGO_PKG_VERSION"),
                    pending.len()
                );
                for name in st.datasets().keys() {
                    tracing::info!(target: "sparkles",
                        "  dataset /{name}  →  /{name}/sparql  /{name}/update  /{name}/data"
                    );
                }
                // pin expiry, scheduled pins, and history that ages out of the window
                if !st.read_only {
                    http::history::spawn_tick(st.clone(), Duration::from_secs(60));
                }
                // expiry of the scratch branches that MCP agents leave behind, under the
                // flag and each dataset's own `memory.scratchBranches.ttl`
                #[cfg(feature = "mcp")]
                mcp::branches::spawn_server_expiry(&st);
                // the SIGHUP listeners register one after another without an await
                // between them, the settings and models first, so that a reload sent
                // once the process catches the signal reaches all of them
                #[cfg(unix)]
                settings::spawn_reload_on_sighup(st.clone(), models);
                auth::spawn_reload_on_sighup(&st);
                #[cfg(unix)]
                {
                    let st_rep = st.clone();
                    if let Ok(mut hup) =
                        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
                    {
                        tokio::spawn(async move {
                            while hup.recv().await.is_some() {
                                st_rep.replication.reload_on_sighup(&st_rep).await;
                            }
                        });
                    }
                }
                st.replication.start_background(st.clone());
                if let Some(rl) = &st.rate_limit {
                    ratelimit::spawn_sweeper(rl.clone(), Duration::from_secs(60));
                    #[cfg(unix)]
                    if limit_sources.file.is_some() {
                        ratelimit::spawn_reload_on_sighup(rl.clone(), limit_sources);
                    }
                }
                // after every SIGHUP listener above, since a SIGHUP that nothing
                // listens for would end the process
                if watch_config {
                    config_watch::start(watched)?;
                }
                // the listener is bound: open the datasets, then finish startup and
                // become ready (spec C01 §4.1)
                let notify = fatal_notify.clone();
                let opening =
                    startup::spawn(st.clone(), pending, open_options, after_open, move |e| {
                        tracing::error!(target: "sparkles", "startup failed, stopping: {e:#}");
                        *fatal.lock() = Some(e);
                        notify.notify_one();
                    });
                let stop_opening = opening.stop_flag();
                if prewarm {
                    *prewarm_slot.lock() = prewarm::start(st.clone(), prewarm_interval);
                }
                *startup_slot.lock() = Some(opening);
                let st2 = st.clone();
                let app = http::router(st.clone());
                let (draining_tx, draining) = tokio::sync::oneshot::channel();
                let shutdown = async move {
                    tokio::select! {
                        _ = shutdown_signal() => {}
                        _ = fatal_notify.notified() => {}
                    }
                    // before the requests drain: startup opens no more datasets
                    startup::begin_shutdown(&st2, &stop_opening);
                    // open MCP streams would hold the shutdown up
                    #[cfg(feature = "mcp")]
                    if let Some(m) = mcp::http::conf(&st2) {
                        m.shutdown.cancel();
                    }
                    tracing::info!(target: "sparkles", "shutting down: finishing requests in flight (up to {grace:?})");
                    let _ = draining_tx.send(());
                };
                // over TLS the connection's handshakes run beside the accept loop, and
                // requests say they came over https
                #[cfg(feature = "tls")]
                let (tls, tcp) = match (certs, tcp) {
                    (Some(c), Some(l)) => {
                        tls::spawn_reload(c.clone());
                        (
                            Some(tls::TlsListener::new(
                                l,
                                tls::server_config_with_client_ca(c, tls_client_ca.as_deref())?,
                            )?),
                            None,
                        )
                    }
                    (_, l) => (None, l),
                };
                #[cfg(feature = "tls")]
                if let Some(l) = tls {
                    let app = app.layer(axum::middleware::map_request(tls::mark_https));
                    let service = app.into_make_service_with_connect_info::<auth::Peer>();
                    use std::future::IntoFuture;
                    let serve = axum::serve(l, service).with_graceful_shutdown(shutdown);
                    let drained = shutdown::drain(serve.into_future(), draining, grace).await?;
                    if drained == shutdown::Drained::GraceElapsed {
                        tracing::warn!(target: "sparkles",
                            "shutdown grace of {grace:?} elapsed: cancelling the requests still in flight"
                        );
                    }
                    return anyhow::Ok(());
                }
                // the peer address feeds trusted-proxy checks
                let service = app.into_make_service_with_connect_info::<auth::Peer>();
                use std::future::IntoFuture;
                #[cfg(unix)]
                let drained = match (unix, tcp) {
                    (Some(l), _) => {
                        let serve = axum::serve(l, service).with_graceful_shutdown(shutdown);
                        shutdown::drain(serve.into_future(), draining, grace).await?
                    }
                    (None, Some(l)) => {
                        let serve = axum::serve(l, service).with_graceful_shutdown(shutdown);
                        shutdown::drain(serve.into_future(), draining, grace).await?
                    }
                    (None, None) => shutdown::Drained::Finished,
                };
                #[cfg(not(unix))]
                let drained = match tcp {
                    Some(l) => {
                        let serve = axum::serve(l, service).with_graceful_shutdown(shutdown);
                        shutdown::drain(serve.into_future(), draining, grace).await?
                    }
                    None => shutdown::Drained::Finished,
                };
                if drained == shutdown::Drained::GraceElapsed {
                    tracing::warn!(target: "sparkles",
                        "shutdown grace of {grace:?} elapsed: cancelling the requests still in flight"
                    );
                }
                anyhow::Ok(())
            };
            let served = rt.block_on(async move {
                tokio::spawn(serve)
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!("the server task failed: {e}")))
            });
            // cancels what still runs (dropping a request's future sets its cancel flag)
            // and waits a little for it to stop; a write stops before its commit or
            // finishes it
            rt.shutdown_timeout(shutdown::CANCEL_WAIT);
            // a shutdown while datasets open waits for those opening now, and leaves
            // the rest registered for the next start
            if let Some(s) = startup_after.lock().take() {
                s.stop_and_join();
            }
            auth::flush(&st_after);
            if prewarm {
                // the worker holds the server's state: it ends before the last recording
                if let Some(w) = prewarm_after.lock().take() {
                    w.stop_and_join();
                }
                prewarm::record_all(&st_after);
            }
            // flush spans and metrics of the last requests (bounded)
            otel_guard.shutdown();
            match fatal_after.lock().take() {
                Some(e) => Err(e),
                None => served,
            }
        }
        #[cfg(feature = "mcp")]
        Cmd::Mcp(args) => mcp::run(args, opts),
        #[cfg(feature = "mcp")]
        Cmd::Ask(args) => ask::run_cli(args, opts),
        #[cfg(feature = "mcp")]
        Cmd::Ingest(args) => ingest::cli::run_cli(args, opts),
        #[cfg(feature = "memory")]
        Cmd::Memory(args) => memory_cmd::run(args, opts),
        #[cfg(feature = "memory")]
        Cmd::Graphrag(args) => graphrag::cli::run(args, opts),
        #[cfg(feature = "fmt")]
        Cmd::Fmt(args) => fmt::run(args),
        #[cfg(feature = "fmt")]
        Cmd::Lint(args) => fmt::lint::run(args),
        #[cfg(feature = "fmt")]
        Cmd::Lsp(args) => lsp::run(args, sparkles::io::well_known_prefixes),
        Cmd::Openapi { format } => openapi::print(format),
        Cmd::Completions(args) => {
            cli_docs::completions(args, <Cli as clap::CommandFactory>::command())
        }
        Cmd::Man(args) => cli_docs::man(args, <Cli as clap::CommandFactory>::command()),
        Cmd::Shex(args) => shex_cmd::run(args, opts),
        Cmd::Tools(cmd) => tools::run(cmd, opts),
        Cmd::Config(args) => config_cmd::run(args),
        Cmd::Csv(args) => csv_cmd::run(args),
        Cmd::Map(args) => map_cmd::run(args, opts),
        Cmd::Load {
            loc,
            graph,
            files,
            csv,
            compression,
            parse_mode,
            auto_buffer_bytes,
            jsonld_streaming,
            lenient,
            check,
            strict,
            message,
            server,
            dataset,
            insecure_http,
        } => {
            let message = message
                .as_deref()
                .map(sparkles::annotations::validate_user_message)
                .transpose()?
                .flatten();
            // a template with --lookup reads the database's head before the load
            let early = match (&loc, csv.lookup) {
                (Some(loc), true) => Some(open_for_write(loc, opts.clone(), no_validate)?),
                _ => None,
            };
            let lookup = early.as_ref().map(|db| {
                let snapshot = db.snapshot();
                sparkles::tabular::template::Lookup {
                    prefixes: db.prefixes().into_iter().collect(),
                    commit: db.head_commit().seq,
                    snapshot,
                    graphs: None,
                }
            });
            // tables become temporary N-Triples files, kept until the load is done, and
            // a mapping's quads go into --graph when it is given
            let mut csv = csv;
            csv.graph = graph.clone();
            let prepared = csv_cmd::prepare(&files, &csv, lookup)?;
            let files = &prepared.files;
            // the term checks read the files once before anything is written
            if check {
                let explicit = match compression.as_str() {
                    "auto" => None,
                    c => Some(sparkles::codec::Codec::parse(c)?),
                };
                tools::convert::precheck(files, explicit, lenient, strict)?;
            }
            let Some(loc) = loc else {
                if parse_mode != sparkles::io::ParseMode::Auto
                    || auto_buffer_bytes.is_some()
                    || jsonld_streaming
                {
                    bail!(
                        "--parse-mode, --auto-buffer-bytes and --jsonld-streaming apply to a local database (--loc) only"
                    );
                }
                if lenient {
                    bail!("--lenient applies to a local database (--loc) only");
                }
                let ds = remote_dataset(server.as_deref(), dataset.as_deref())?;
                #[cfg(feature = "auth")]
                return remote::client::load(
                    server.as_deref(),
                    insecure_http,
                    &ds,
                    graph.as_deref(),
                    files,
                    message.as_deref(),
                );
                #[cfg(not(feature = "auth"))]
                return no_remote(&ds, insecure_http);
            };
            if files.is_empty() {
                bail!("no files given");
            }
            let store = match early {
                Some(db) => db,
                None => open_for_write(&loc, opts, no_validate)?,
            };
            report_index_overrides(&store, cli.vocab_codec, cli.no_patterns);
            let g = graph.map(oxrdf::NamedNode::new).transpose()?;
            let explicit = match compression.as_str() {
                "auto" => None,
                c => Some(sparkles::codec::Codec::parse(c)?),
            };
            let sources =
                files
                    .iter()
                    .zip(&prepared.names)
                    .zip(&prepared.converted)
                    .map(|((f, name), &converted)| -> Result<Source> {
                        let mut s = Source::from_path(f, g.clone())?;
                        s.name = name.clone();
                        // a converted table is plain N-Triples
                        s.compression = if converted { None } else { explicit };
                        s.lenient = lenient;
                        s.parse_mode = parse_mode;
                        s.auto_buffer_bytes = auto_buffer_bytes;
                        if jsonld_streaming
                            && let sparkles::io::RdfSyntax::Rdf(oxrdfio::RdfFormat::JsonLd {
                                profile,
                            }) = &mut s.format
                        {
                            *profile |= oxrdfio::JsonLdProfile::Streaming;
                        }
                        // fail before loading anything
                        s.codec()?;
                        Ok(s)
                    })
                    .collect::<Result<Vec<_>>>()?;
            let t = Instant::now();
            let before = store.snapshot().len();
            let wopts = sparkles::guard::WriteOptions {
                message,
                ..Default::default()
            };
            let r = store.load_with(&sources, sparkles::commit::CommitKind::Load, &wopts)?;
            let after = store.snapshot().len();
            let secs = t.elapsed().as_secs_f64();
            eprintln!(
                "loaded {} quads in {:.2}s ({:.0} quads/s); database now has {after} quads; commit {}{}",
                after - before,
                secs,
                (after - before) as f64 / secs.max(1e-9),
                r.commit.seq,
                validation_note(r.validation.as_deref())
            );
            Ok(())
        }
        Cmd::Query {
            loc,
            data,
            query,
            results: fmt,
            execution,
            explain,
            live,
            time,
            timeout,
            at,
            memory_mb,
            text,
            server,
            dataset,
            insecure_http,
            rdfs,
            rdfs_graph,
            reasoning,
            profile,
            rules,
            max_derived,
            describe,
            describe_labels,
            describe_reifiers,
            describe_max_triples,
            describe_max_depth,
            outbound,
        } => {
            use cli_target::{QueryLocal, Selectors, Target};
            let target = cli_target::exit_on_usage(
                Selectors {
                    loc: loc.as_deref(),
                    server: server.as_deref(),
                    dataset: dataset.as_deref(),
                    insecure_http,
                }
                .query(&data, cli.branch.as_deref(), live, || {
                    std::env::var_os("SPARKLES_SERVER")
                }),
            )?;
            let read_query = || match (query, text) {
                (Some(f), _) => Ok(std::fs::read_to_string(f)?),
                (None, Some(t)) => Ok(t),
                _ => bail!("no query given"),
            };
            let query_aggregate_errors = cli.aggregate_errors.clone();
            let local = match target {
                Target::Local(local) => local,
                #[cfg(feature = "auth")]
                Target::Remote(target) => {
                    cli_target::exit_on_usage(remote_query_flags.validate(live))?;
                    if live {
                        return views_cmd::live(target, &read_query()?, &fmt);
                    }
                    // the server's DESCRIBE request parameters, over the dataset's setting
                    let mut params: Vec<(&str, String)> = Vec::new();
                    if let Some(execution) = &execution {
                        params.push(("execution", execution.clone()));
                    }
                    if let Some(m) = &describe {
                        sparkles::sparql::describe::DescribeMode::parse(m)?;
                        params.push(("describe", m.clone()));
                    }
                    if describe_labels {
                        params.push(("describe-labels", "true".into()));
                    }
                    if describe_reifiers {
                        params.push(("describe-reifiers", "true".into()));
                    }
                    if let Some(n) = describe_max_triples {
                        params.push(("describe-max-triples", n.to_string()));
                    }
                    if let Some(m) = &query_aggregate_errors {
                        params.push(("aggregate-errors", m.clone()));
                    }
                    if let Some(n) = describe_max_depth {
                        params.push(("describe-max-depth", n.to_string()));
                    }
                    if let Some(r) = &reasoning {
                        params.push(("reasoning", r.clone()));
                    }
                    if let Some(p) = &profile {
                        params.push(("reasoningProfile", p.clone()));
                    }
                    if let Some(n) = max_derived.filter(|&n| n > 0) {
                        params.push(("maxDerived", n.to_string()));
                    }
                    if rules.is_some() {
                        bail!("--rules needs a local database (--loc or --data), not --server");
                    }
                    let accept = (!explain)
                        .then(|| remote::client::accept_for(&fmt))
                        .transpose()?;
                    return remote::client::query(target, &read_query()?, accept, timeout, &params);
                }
            };
            let outbound = outbound.local_policy()?;
            let q = read_query()?;
            // The dataset's query defaults (RDFS on read, the inferred overlay and
            // DESCRIBE), as a server and the library apply them.
            let (ds, _main) = match local {
                QueryLocal::Store(loc) => branch_cmd::open_query_db(loc, opts)?,
                QueryLocal::Memory(data) => open_or_load(None, data, opts)?,
            }
            .into_dataset();
            // a query that reads views waits for them to be recovered or built
            if q.contains(sparkles::incr::VIEW_NS) && ds.state().views.has_views() {
                ds.views().settle(Duration::from_secs(3600));
            }
            let store = ds.store();
            let defaults = ds.query_options();
            use sparkles::sparql::rdfs::{RdfsOnRead, RdfsSchema, SchemaSource};
            // `--rdfs` and `--rdfs-graph` override the dataset's RDFS on read
            let rdfs = match (rdfs, rdfs_graph) {
                (Some(f), _) => Some(Arc::new(RdfsOnRead::fixed(RdfsSchema::from_triples(
                    &rdfs::read_file(&f).with_context(|| format!("--rdfs {}", f.display()))?,
                )))),
                (None, Some(g)) => Some(Arc::new(RdfsOnRead::new(SchemaSource::Graph(
                    (g != "default").then_some(g),
                )))),
                (None, None) => defaults.rdfs.clone(),
            };
            let qopts = QueryOptions {
                timeout: timeout.map(Duration::from_secs_f64),
                max_memory_bytes: (memory_mb > 0).then_some(memory_mb << 20),
                allow_service: true,
                outbound,
                prefixes: store.prefixes().into_iter().collect(),
                rdfs,
                describe: {
                    let mut d = defaults.describe.clone();
                    if let Some(m) = &describe {
                        d.mode = sparkles::sparql::describe::DescribeMode::parse(m)?;
                    }
                    d.labels |= describe_labels;
                    d.reifiers |= describe_reifiers;
                    d.lowered(describe_max_triples, describe_max_depth)
                },
                aggregate_errors: match &query_aggregate_errors {
                    Some(m) => Some(m.parse()?),
                    None => defaults.aggregate_errors,
                },
                ..defaults
            };
            let qopts = query_reasoning_options(
                &ds,
                qopts,
                reasoning.as_deref(),
                profile,
                rules,
                max_derived,
            )?;
            let snap = match at {
                Some(a) => {
                    let a: sparkles::history::At = a.parse()?;
                    let (snap, r) = store.snapshot_at(&a, &Default::default())?;
                    eprintln!("at commit {} ({})", r.commit.seq, r.commit.timestamp());
                    snap
                }
                None => store.snapshot(),
            };
            use sparkles::sparql::{ExecutionMode, QueryExecution};
            // the text table measures every row before it prints one, and `--explain`
            // prints the eager explanation
            let mode = sparkles::sparql::choose_execution(&sparkles::sparql::Consumer {
                requested: execution
                    .as_deref()
                    .map(|name| ExecutionMode::parse(name).unwrap_or(ExecutionMode::Eager)),
                exact_total: fmt == "text",
                plan: explain,
                ..Default::default()
            })?;
            // the result of a default automatic run that stayed eager, printed as an eager
            // query's is
            let mut collected = None;
            if mode != ExecutionMode::Eager {
                let mut cursor = sparkles::sparql::query_execution(
                    snap.clone(),
                    &q,
                    &qopts,
                    &Default::default(),
                    mode,
                )?;
                if explain {
                    println!("{}", cursor.plan_json()?);
                    return Ok(());
                }
                if execution.is_none()
                    && let QueryExecution::Eager(result) = cursor
                {
                    collected = Some(result.into_result());
                } else {
                    let out = std::io::stdout();
                    let mut out = out.lock();
                    // the eager path ends a solutions answer with a newline, so a streamed one
                    // does too, while a graph answer ends as its serializer leaves it
                    let solutions = match &cursor {
                        QueryExecution::Select(_) | QueryExecution::Ask(_) => true,
                        QueryExecution::Eager(result) => {
                            matches!(result.result().kind, QueryKind::Select | QueryKind::Ask)
                        }
                        QueryExecution::Graph(_) => false,
                    };
                    match &mut cursor {
                        QueryExecution::Eager(result) => {
                            let result = result.result();
                            match result.kind {
                                QueryKind::Select | QueryKind::Ask => {
                                    let format = SolutionsFormat::from_name(if fmt == "text" {
                                        "tsv"
                                    } else {
                                        &fmt
                                    })
                                    .context("unknown result format")?;
                                    results::write_solutions(result, format, &mut out, None)?;
                                }
                                _ => {
                                    if let Some(format) = if fmt == "text" {
                                        Some(oxrdfio::RdfFormat::Turtle)
                                    } else {
                                        results::rdf_format_from_name(&fmt)
                                    } {
                                        results::write_graph(
                                            result,
                                            format,
                                            &store.prefixes(),
                                            &mut out,
                                        )?;
                                    } else {
                                        let format =
                                            http::jena_formats::JenaFormat::from_name(&fmt)
                                                .context("unknown RDF format")?;
                                        results::write_jena_graph(result, format, &mut out)?;
                                    }
                                }
                            }
                        }
                        QueryExecution::Select(c) => {
                            let format = SolutionsFormat::from_name(if fmt == "text" {
                                "tsv"
                            } else {
                                &fmt
                            })
                            .context("unknown result format")?;
                            results::write_cursor_solutions(c, format, &mut out, None)?;
                        }
                        QueryExecution::Ask(result) => {
                            let format = SolutionsFormat::from_name(if fmt == "text" {
                                "tsv"
                            } else {
                                &fmt
                            })
                            .context("unknown result format")?;
                            results::write_solutions(result.result(), format, &mut out, None)?;
                        }
                        QueryExecution::Graph(c)
                            if fmt == "sparkles"
                                || fmt == SolutionsFormat::Sparkles.media_type() =>
                        {
                            results::write_cursor_graph_native_json(c, &mut out, None, None)?;
                        }
                        QueryExecution::Graph(c) => {
                            let format = if fmt == "text" {
                                Some(oxrdfio::RdfFormat::Turtle)
                            } else {
                                results::rdf_format_from_name(&fmt)
                            };
                            if let Some(format) = format {
                                let prefixes = store.prefixes().into_iter().collect::<Vec<_>>();
                                sparkles::sparql::cursor::graph::write_cursor_graph(
                                    c, format, &mut out, None, &prefixes,
                                )?;
                            } else {
                                let format = http::jena_formats::JenaFormat::from_name(&fmt)
                                    .context("unknown RDF format")?;
                                results::write_cursor_jena_graph(c, format, &mut out, None)?;
                            }
                        }
                    }
                    if solutions {
                        writeln!(out)?;
                    }
                    if time {
                        let stats = cursor.stats();
                        eprintln!(
                            "\nparse {:.2} ms · plan {:.2} ms · exec {:.2} ms · total {:.2} ms",
                            stats.timing.parse_ms,
                            stats.timing.plan_ms,
                            stats.timing.exec_ms,
                            stats.timing.total_ms
                        );
                        eprintln!("{}", cursor.plan_json()?);
                    }
                    return Ok(());
                }
            }
            if explain {
                let (sse, plan) = sparkles::sparql::explain(snap, &q, &qopts)?;
                println!("{sse}\n");
                print_plan(&plan);
                return Ok(());
            }
            let r = match collected {
                Some(r) => r,
                None => sparkles::sparql::query(snap, &q, &qopts)?,
            };
            let out = std::io::stdout();
            let mut out = out.lock();
            match r.kind {
                QueryKind::Select | QueryKind::Ask if fmt == "text" => {
                    print_table(&r, store, &mut out)?
                }
                QueryKind::Select | QueryKind::Ask => {
                    let f = SolutionsFormat::from_name(&fmt).context("unknown result format")?;
                    results::write_solutions(&r, f, &mut out, None)?;
                    writeln!(out)?;
                }
                _ => {
                    let f = if fmt == "text" {
                        Some(oxrdfio::RdfFormat::Turtle)
                    } else {
                        results::rdf_format_from_name(&fmt)
                    };
                    // Jena's TriX, RDF Thrift, RDF Protobuf and RDF/JSON
                    let jena = f
                        .is_none()
                        .then(|| http::jena_formats::JenaFormat::from_name(&fmt))
                        .flatten();
                    match jena {
                        Some(j) => results::write_jena_graph(&r, j, &mut out)?,
                        None => results::write_graph(
                            &r,
                            f.context("unknown RDF format")?,
                            &store.prefixes(),
                            &mut out,
                        )?,
                    }
                }
            }
            if time {
                eprintln!(
                    "\nparse {:.2} ms · plan {:.2} ms · exec {:.2} ms · total {:.2} ms",
                    r.timing.parse_ms, r.timing.plan_ms, r.timing.exec_ms, r.timing.total_ms
                );
                print_plan_stderr(r.plan());
            }
            Ok(())
        }
        Cmd::Update(_) => unreachable!("update has its own dispatch"),
        Cmd::Patch(a) => patch_cmd::run(a, opts, no_validate),
        #[cfg(feature = "auth")]
        Cmd::Auth { cmd } => auth::cli::run(cmd),
        Cmd::Index { cmd } => index_cmd::run(cmd, opts),
        Cmd::Vector(a) => vector_cmd::cli(a, opts),
        Cmd::GeoIndex(a) => geo_index_cmd::run(a, opts),
        Cmd::TextIndex(a) => index_cmd::run_text(a, opts),
        Cmd::Log {
            loc,
            limit,
            before,
            after,
            at,
            format,
        } => {
            // a branch's own commits, from its directory's files
            let loc = match branch_cmd::branch() {
                Some(b) => branch_cmd::branch_dir(&loc, b)?,
                None => loc,
            };
            print_log(&loc, limit, before, after, at.as_deref(), &format)
        }
        Cmd::Dump(args) => dump_cmd::run(args, opts),
        Cmd::Snapshot { cmd } => snapshot_cmd(cmd, opts),
        Cmd::Algo { cmd } => algo_cmd::run(cmd, opts),
        #[cfg(feature = "ontology")]
        Cmd::Ontology { cmd } => ontology_cmd::run(cmd, opts),
        Cmd::Queries { cmd } => queries_cmd::run(cmd, opts),
        #[cfg(feature = "graphql")]
        Cmd::Graphql(args) => graphql::run(args, opts),
        Cmd::Diff {
            loc,
            from,
            to,
            graph,
            format,
        } => diff_cmd(&loc, &from, &to, graph.as_deref(), &format, opts),
        Cmd::History {
            loc,
            subject,
            predicate,
            object,
            graph,
            from,
            to,
            op,
            limit,
            desc,
            format,
        } => history_cmd(
            &loc,
            HistoryArgs {
                subject,
                predicate,
                object,
                graph,
                from,
                to,
                op,
                limit,
                desc,
                format,
            },
            opts,
        ),
        #[cfg(any(feature = "shacl", feature = "shex"))]
        Cmd::Validation(args) => validation_cmd::run(args, opts),
        Cmd::Quota(args) => quota_cmd::run(args, opts),
        Cmd::Settings(args) => settings_cmd::run(
            args,
            #[cfg(any(feature = "shacl", feature = "shex"))]
            opts,
            #[cfg(any(feature = "shacl", feature = "shex"))]
            settings_server_explicit,
        ),
        Cmd::Secrets(args) => secrets_cmd::run(args),
        Cmd::Notify(args) => notify_cmd::run(args),
        Cmd::Models(args) => models_cmd::run(args),
        #[cfg(feature = "text-cjk-dict")]
        Cmd::TextDict(args) => text_dict_cmd::run(args),
        Cmd::Dataset { cmd } => dataset_cmd::run(cmd, opts),
        #[cfg(feature = "auth")]
        Cmd::Source(args) => resources_cmd::run(args),
        Cmd::Compaction(args) => compaction_cmd::run(args, opts),
        Cmd::Views(args) => views_cmd::run(args, opts),
        #[cfg(feature = "auth")]
        Cmd::Ping(args) => ping_cmd::run(args),
        Cmd::VocabIndex { loc } => {
            let store = Store::open(&loc, opts)?;
            match store.add_numeric_column()? {
                Some(0) => println!("the vocabulary holds no numeric literals, no vocab.num"),
                Some(n) => println!("wrote vocab.num ({n} values)"),
                None => println!("the current index already has vocab.num"),
            }
            Ok(())
        }
        Cmd::DescribeSettings(args) => describe_cmd::run(args, opts),
        Cmd::Compact {
            loc,
            if_due,
            partial,
        } => {
            let partial = partial
                .map(|p| {
                    sparkles::store::PartialMode::parse(&p).with_context(|| {
                        format!("--partial expects auto, off or always, not {p:?}")
                    })
                })
                .transpose()?;
            let store = branch_cmd::open_db(&loc, opts)?;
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
            report_index_overrides(&store, cli.vocab_codec, cli.no_patterns);
            let t = Instant::now();
            let rep = store.compact_with(&sparkles::store::CompactOptions {
                partial,
                ..Default::default()
            })?;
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
        #[cfg(feature = "backup")]
        Cmd::Repo { cmd } => backup_cmd::run_repo(cmd),
        Cmd::Replication(cmd) => replication::cli::run(cmd),
        #[cfg(feature = "backup")]
        Cmd::Backup { cmd: Some(cmd), .. } => backup_cmd::run_backup(cmd, opts),
        Cmd::Backup {
            loc,
            out,
            compress,
            license,
            ..
        } => {
            // clap requires --loc without a subcommand
            let loc = loc.context("--loc is required")?;
            let store = Store::open(&loc, opts)?;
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
            let p = store.backup_with(&out, &name, codec, compress.level(), compress.threads())?;
            let size = std::fs::metadata(&p).map_or(0, |m| m.len());
            eprintln!(
                "backup written to {} ({}, {:.1}s)",
                p.display(),
                sparkles::error::human_bytes(size),
                t.elapsed().as_secs_f64()
            );
            Ok(())
        }
        Cmd::Clone {
            loc,
            to,
            inferences,
            at,
            graphs,
            mode,
        } => {
            let at: Option<sparkles::history::At> = at.as_deref().map(str::parse).transpose()?;
            let inferences = clone::Inferences::parse(&inferences).with_context(|| {
                format!("--inferences must be copy or drop, not '{inferences}'")
            })?;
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
            };
            if !loc.join("CURRENT").exists() {
                bail!("{} is not a Sparkles database (no CURRENT)", loc.display());
            }
            if to.exists() && std::fs::read_dir(&to)?.next().is_some() {
                bail!("{} exists and is not empty", to.display());
            }
            let (dataset, _main) = branch_cmd::open_db(&loc, opts)?.into_dataset();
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
        Cmd::Check {
            loc,
            data,
            format,
            quick,
        } => check_cmd::run(loc, data, &format, quick),
        Cmd::Migrate(a) => migrate_cmd::run(a),
        Cmd::Branch { cmd } => branch_cmd::run_branch(cmd, opts),
        Cmd::Git { cmd } => git_cmd::run(cmd, opts),
        Cmd::Merge(a) => {
            let code = branch_cmd::run_merge(a, opts)?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Cmd::Revert(a) => {
            let pick = branch_cmd::Pick::Revert { commit: a.commit };
            let code = branch_cmd::run_pick(pick, a.pick, opts)?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Cmd::CherryPick(a) => {
            let pick = branch_cmd::Pick::CherryPick {
                source: a.source,
                commit: a.commit,
            };
            let code = branch_cmd::run_pick(pick, a.pick, opts)?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Cmd::Stats { loc, patterns } => {
            let store = branch_cmd::open_db(&loc, opts)?;
            let s = store.snapshot();
            let g = &s.generation;
            println!("generation      {}", g.name);
            println!("quads           {}", s.len());
            println!("  base          {}", g.meta.quads);
            println!(
                "  delta +/-     {} / {}",
                s.delta.inserts(),
                s.delta.deletes()
            );
            println!(
                "terms           {} (+{} delta)",
                g.vocab.len(),
                g.dvocab.len()
            );
            println!(
                "index format    {}, vocabulary {}",
                g.meta.format_version,
                if g.vocab.is_fsst() { "fsst" } else { "front" }
            );
            println!("subjects        {}", g.stats.distinct_subjects);
            println!("predicates      {}", g.stats.distinct_predicates);
            println!("objects         {}", g.stats.distinct_objects);
            println!("named graphs    {}", s.graph_ids()?.len());
            if let Some(info) = state::read_reasoning_file(&loc) {
                println!("reasoning       {}", reasoning::status_line(&info, &store));
            }
            if let Some(v) = validation_stats(&store) {
                println!("validation      {v}");
            }
            println!(
                "disk            {:.1} MiB",
                store.disk_bytes() as f64 / (1 << 20) as f64
            );
            let mut preds = g.stats.predicates.clone();
            preds.sort_by_key(|p| std::cmp::Reverse(p.count));
            println!("\ntop predicates:");
            for p in preds.iter().take(20) {
                let name = s
                    .term(sparkles::id::Id(p.p))
                    .map(|t| t.to_string())
                    .unwrap_or_default();
                println!(
                    "  {:>12}  {name}  (S {}, O {})",
                    p.count, p.distinct_subjects, p.distinct_objects
                );
            }
            if patterns {
                print_patterns(&s)?;
            }
            Ok(())
        }
        #[cfg(not(feature = "reasoning"))]
        Cmd::Infer { .. } => bail!("built without the `reasoning` feature"),
        #[cfg(feature = "reasoning")]
        Cmd::Infer { cmd, args } => {
            let InferArgs {
                run,
                clear,
                status,
                diff,
                query_default,
                query_only,
                why,
                why_not,
                max_missing,
                max_hypotheses,
                source,
                max_trees,
                max_depth,
            } = args;
            let (explicit_run, run) = match cmd {
                Some(InferCmd::Run(args)) => (true, args),
                None => (false, run),
            };
            let InferRunArgs {
                loc,
                profile,
                rules,
                vocab,
                geo_default_geometry,
                full,
                check,
                justify,
                max_checks,
                checks,
                limit,
                no_inferences,
                graphs,
                closure,
                format,
                timeout,
                data_graphs,
                ontology_graphs,
                imports,
                location_mapping,
                refresh_imports,
                threads,
                max_inferred,
                outbound,
            } = run;
            let loc = loc.context("--loc is required")?;
            use sparkles_reasoner::diagnostics::{self, Closure, DiagnoseOptions};
            if let Some(range) = diff {
                return entailment_diff_cli(
                    &loc,
                    &range,
                    opts,
                    profile.as_deref(),
                    rules.as_deref(),
                    &vocab,
                    geo_default_geometry,
                    &data_graphs,
                    &ontology_graphs,
                    imports.as_deref(),
                    location_mapping.as_deref(),
                    threads,
                    max_inferred,
                    timeout,
                    &format,
                );
            }
            if why.is_some() || why_not.is_some() {
                let mode = if why_not.is_some() { "whyNot" } else { "why" };
                let text = why.or(why_not).expect("explanation text");
                return explain_cli(
                    &loc,
                    &text,
                    mode,
                    source.as_deref(),
                    profile.as_deref(),
                    max_trees,
                    max_depth,
                    max_missing,
                    max_hypotheses,
                    timeout,
                    &format,
                );
            }
            // bad check options exit with 2, before any work
            let closure = match Closure::parse(&closure) {
                Some(c) => c,
                None => {
                    eprintln!("error: unknown closure '{closure}' (expected subclass or none)");
                    std::process::exit(2);
                }
            };
            if let Err(bad) = diagnostics::select_checks(&checks) {
                eprintln!("error: unknown diagnostics check '{bad}'");
                std::process::exit(2);
            }
            let graphs = match diagnostics::parse_graphs(&graphs) {
                Ok(g) => g,
                Err(bad) => {
                    eprintln!("error: --graph must be default or an absolute IRI, not '{bad}'");
                    std::process::exit(2);
                }
            };
            let extras = sparkles_reasoner::Extras::parse(&vocab, geo_default_geometry)?;
            extras.validate()?;
            if check && !(1..=diagnostics::MAX_LIMIT).contains(&limit) {
                eprintln!(
                    "error: --limit must be between 1 and {}",
                    diagnostics::MAX_LIMIT
                );
                std::process::exit(2);
            }
            let diagnostic_timeout = if check {
                validation_timeout(timeout)
            } else {
                None
            };
            if !loc.join("CURRENT").exists() {
                bail!("{} is not a Sparkles database (no CURRENT)", loc.display());
            }
            let store = open_for_write(&loc, opts, no_validate)?;
            if let Some(mode) = &query_default {
                use sparkles::reasoning::setting;
                let mut s = setting::read(&loc).unwrap_or_default();
                s.default = Some(mode.clone());
                if query_only {
                    if let Some(f) = &rules {
                        s.profile = Some("rules".into());
                        s.rules = Some(
                            std::fs::read_to_string(f)
                                .with_context(|| format!("reading {}", f.display()))?,
                        );
                    } else if let Some(p) = &profile {
                        // a shacl-af profile runs only in a materialization, so a query
                        // could never derive with it
                        if matches!(
                            p.parse::<sparkles_reasoner::Profile>(),
                            Ok(sparkles_reasoner::Profile::ShaclAf(_))
                        ) {
                            eprintln!(
                                "error: --query-only cannot take the shacl-af profile, whose \
                                 rules run only in a materialization"
                            );
                            std::process::exit(2);
                        }
                        s.profile = Some(p.clone());
                        s.rules = None;
                    }
                    // a fetch loads graphs into the store and records them with a
                    // materialization, which a query-only setting does not have
                    if refresh_imports || imports.as_deref() == Some("fetch") {
                        eprintln!(
                            "error: --query-only takes --imports none or dataset, and no \
                             --refresh-imports; fetch the imports with a materialization"
                        );
                        std::process::exit(2);
                    }
                    if let Some(i) = cli_inputs(
                        &data_graphs,
                        &ontology_graphs,
                        imports.as_deref(),
                        location_mapping.as_deref(),
                    )? {
                        i.validate()?;
                        s.inputs = Some(serde_json::to_value(&i)?);
                    }
                }
                s.validate()?;
                setting::write(&loc, Some(&s))?;
                eprintln!("query-time reasoning default set to {mode}");
                if query_only
                    || (profile.is_none() && rules.is_none() && !check && extras.is_empty())
                {
                    return Ok(());
                }
            }
            if status {
                return print_reasoning_status(&loc, &store, &format);
            }
            if clear {
                let n = sparkles_reasoner::clear(&store)?;
                state::write_reasoning_file(&loc, None)?;
                eprintln!("removed {n} inferred triples");
                return Ok(());
            }
            if explicit_run || !check || profile.is_some() || rules.is_some() || !extras.is_empty()
            {
                let profile = match rules {
                    Some(f) => sparkles_reasoner::Profile::Rules(std::fs::read_to_string(f)?),
                    None => {
                        let p = profile.as_deref().unwrap_or("rdfs");
                        p.parse()
                            .map_err(|_| anyhow::anyhow!("unknown profile '{p}'"))?
                    }
                };
                // the previous materialization, updated incrementally when it can be
                let previous = state::read_reasoning_file(&loc);
                let since = if full {
                    None
                } else {
                    reasoning::incremental_since(previous.as_ref(), &store)
                };
                // the input graphs: as given, else as recorded
                let inputs = match cli_inputs(
                    &data_graphs,
                    &ontology_graphs,
                    imports.as_deref(),
                    location_mapping.as_deref(),
                )? {
                    Some(i) => i,
                    None => match &previous {
                        Some(p) => p.run_inputs()?,
                        None => Default::default(),
                    },
                };
                inputs.validate()?;
                let fetched_before: Vec<String> = previous
                    .as_ref()
                    .map(|p| p.fetched_imports.clone())
                    .unwrap_or_default();
                let mut fetched = fetched_before.clone();
                if inputs.imports == sparkles_reasoner::ImportMode::Fetch || refresh_imports {
                    let qopts = QueryOptions {
                        outbound: outbound.local_policy()?,
                        ..Default::default()
                    };
                    let refresh = if refresh_imports {
                        fetched_before
                    } else {
                        Vec::new()
                    };
                    let f = sparkles_reasoner::fetch_imports(&store, &inputs, &refresh, &qopts)?;
                    for i in &f.fetched {
                        eprintln!("fetched owl:imports <{i}>");
                    }
                    for w in &f.warnings {
                        eprintln!("warning: {w}");
                    }
                    fetched.extend(f.fetched);
                }
                // the input graphs' axioms outside OWL 2 RL, in the state the run reads
                // (spec F21 §7)
                #[cfg(not(feature = "ontology"))]
                let inspect: Option<sparkles_reasoner::InspectFn> = None;
                #[cfg(feature = "ontology")]
                let inspect = (profile == sparkles_reasoner::Profile::OwlRl).then(|| {
                    sparkles::handles::ontology::rl_inspector(&store, &inputs, Default::default())
                });
                let r = sparkles_reasoner::materialize_incremental(
                    &store,
                    &profile,
                    &extras,
                    sparkles_reasoner::Incremental { since, cache: None },
                    &sparkles_reasoner::ReasonOptions {
                        inputs: inputs.clone(),
                        threads,
                        max_inferred: no_limit_if_zero(max_inferred),
                        inspect,
                        ..Default::default()
                    },
                )?;
                // lets `sparkles serve` pick the inferences up for this database, with
                // the database's automatic re-run setting kept
                let mut info = reasoning::recorded(&profile, &extras, &r, &store);
                reasoning::record_inputs(&mut info, &inputs, &r, fetched);
                info.auto = previous.and_then(|i| i.auto);
                state::write_reasoning_file(&loc, Some(&info))?;
                eprintln!(
                    "{} inferred triples ({} rules, {} ms; {}) → graph <{}>{}",
                    r.inferred,
                    r.rules,
                    r.millis,
                    reasoning::run_text(&r),
                    sparkles_reasoner::INFERRED_GRAPH,
                    validation_note(r.receipt.as_ref().and_then(|r| r.validation.as_deref()))
                );
                for w in r.warnings {
                    eprintln!("warning: {w}");
                }
            }
            if !check {
                return Ok(());
            }
            let info = state::read_reasoning_file(&loc);
            let has_inferred = info.is_some()
                || store
                    .snapshot()
                    .lookup_iri(sparkles_reasoner::INFERRED_GRAPH)
                    .is_some();
            let default_checked =
                graphs.is_empty() || graphs.iter().any(|g| g == diagnostics::DEFAULT_GRAPH);
            let dopts = DiagnoseOptions {
                checks,
                limit,
                inferences: has_inferred && !no_inferences && default_checked,
                graphs,
                closure,
                timeout: diagnostic_timeout,
                prefixes: store.prefixes().into_iter().collect(),
                grant: None,
            };
            let name = loc
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| "db".into());
            let (diagnostic_dataset, _keep_main) = store.into_dataset();
            let supports = if justify {
                Some(diagnostic_dataset.reasoning().diagnostics_justified(
                    &dopts,
                    &sparkles::reasoning::analysis::AnalysisOptions {
                        timeout: dopts.timeout,
                        ..Default::default()
                    },
                    max_checks,
                )?)
            } else {
                None
            };
            let (report, mut j) = match supports
                .as_ref()
                .map(|supports| {
                    Ok(reasoning::diagnostics_render(
                        &name,
                        supports.diagnostics.clone(),
                    ))
                })
                .unwrap_or_else(|| {
                    reasoning::diagnostics_json(
                        &name,
                        diagnostic_dataset.store(),
                        info.as_ref(),
                        &dopts,
                    )
                }) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("error: {e:#}");
                    std::process::exit(2);
                }
            };
            if let Some(supports) = &supports {
                supports.attach(&mut j);
            }
            if format == "json" {
                println!("{}", serde_json::to_string_pretty(&j)?);
            } else if format == "turtle" {
                let inf = &j["scope"]["inferences"];
                print!(
                    "{}",
                    report.to_turtle(&sparkles_reasoner::diagnostics::ReportContext {
                        dataset: Some(&name),
                        profile: inf["profile"].as_str(),
                        stale: inf["stale"].as_bool(),
                        commits_since: inf["commitsSince"].as_u64(),
                        prefixes: &dopts.prefixes,
                    })
                );
                if let Some(supports) = &supports {
                    print!("{}", supports.supports.to_turtle());
                }
            } else {
                print_diagnostics(&report, &j);
                if let Some(supports) = &supports {
                    for result in &supports.supports.results {
                        if let Some(finding) = &result.finding {
                            println!("justification for {} at {}", finding.check, finding.focus);
                        }
                        for support in &result.justifications {
                            for fact in &support.facts {
                                println!("  {} {}", fact.role, fact.quad);
                            }
                        }
                        if !result.complete {
                            println!("  support search incomplete");
                        }
                    }
                }
            }
            if supports
                .as_ref()
                .is_some_and(|supports| !supports.supports.complete)
            {
                std::process::exit(2);
            }
            std::process::exit(match report.status {
                diagnostics::ReportStatus::NoneFound => 0,
                diagnostics::ReportStatus::ViolationsFound => 1,
                diagnostics::ReportStatus::Incomplete => 2,
            });
        }
        Cmd::Schema {
            loc,
            data,
            graph,
            declared_graph,
            no_inferences,
            declared,
            format,
            timeout,
            max_entries,
            subject_classes,
            shapes,
            draft_shapes,
            support,
            closed,
            max_in,
            max_count,
            max_inverse,
            class,
            min_instances,
            with_inferences,
            profiles,
            diff,
            to,
        } => {
            use sparkles::index::Perm;
            if !class.is_empty() && !draft_shapes && !profiles {
                bail!("--class goes with --draft-shapes or --profiles");
            }
            use sparkles::schema::{GraphSelection, Page, SchemaError, SchemaOptions};
            if draft_shapes {
                return schema_draft(
                    loc,
                    &data,
                    opts,
                    SchemaDraftArgs {
                        graph,
                        format,
                        timeout,
                        max_entries,
                        support,
                        closed,
                        max_in,
                        max_count,
                        max_inverse,
                        classes: class,
                        min_instances,
                        with_inferences,
                    },
                );
            }
            // `void` is the VoID description, `turtle` the description and the declarations
            let (json, void) = match format.as_str() {
                "json" => (true, None),
                "text" => (false, None),
                "void" => (false, Some(false)),
                "turtle" => (false, Some(true)),
                f => bail!("unknown format '{f}' (text, json, void or turtle)"),
            };
            let declared_from_inferred = match declared.as_str() {
                "asserted" => false,
                "all" => true,
                d => bail!("--declared must be asserted or all, not '{d}'"),
            };
            let name = loc
                .as_deref()
                .and_then(|l| l.file_name())
                .map_or_else(|| "data".to_string(), |f| f.to_string_lossy().into_owned());
            let store = open_or_load(loc, &data, opts)?;
            let snap = store.snapshot();
            let sopts = SchemaOptions {
                graph: GraphSelection::parse(&graph).map_err(anyhow::Error::msg)?,
                declared_graph: declared_graph
                    .as_deref()
                    .map(GraphSelection::parse)
                    .transpose()
                    .map_err(anyhow::Error::msg)?,
                inferred_graph: Some(http::INFERRED_GRAPH.to_string()),
                include_inferred: !no_inferences
                    && snap
                        .lookup_iri(http::INFERRED_GRAPH)
                        .is_some_and(|g| snap.count(Perm::Gspo, &[g.0]).unwrap_or(0) > 0),
                declared_from_inferred,
                deadline: timeout.map(|t| Instant::now() + Duration::from_secs_f64(t)),
                cancel: None,
                max_entries,
                term_totals: void.is_some(),
                graphs: None,
                subject_classes,
                // `sparkles schema` is asked for the report itself: it always scans
                statistics_above: None,
            };
            if profiles {
                return schema_profiles(&snap, sopts, class, &format);
            }
            if let Some(from) = diff {
                return schema_diff(&store, &sopts, &from, to.as_deref(), &format);
            }
            let report = match sparkles::schema::discover(&snap, &sopts) {
                Ok(r) => r,
                Err(e @ (SchemaError::Timeout { .. } | SchemaError::TooManyEntries { .. })) => {
                    eprintln!("error: {e}");
                    std::process::exit(2);
                }
                Err(e) => return Err(e.into()),
            };
            // the constraints layer, for the JSON and text reports
            let constraints = match void {
                None => schema_constraints(&store, &snap, &shapes)?,
                Some(_) => None,
            };
            let mut out = std::io::stdout().lock();
            if let Some(declarations) = void {
                let mut prefixes = sparkles::io::standard_prefixes();
                prefixes.extend(store.prefixes());
                let vopts = sparkles::schema::VoidOptions {
                    dataset: &name,
                    declarations,
                    prefixes: prefixes.into_iter().collect(),
                };
                let turtle = oxrdfio::RdfFormat::Turtle;
                let text = sparkles::schema::void_text(&report, &vopts, turtle);
                out.write_all(text.as_bytes())?;
            } else if json {
                // every item on one page
                let summary = report.summary(
                    &name,
                    Page {
                        items: &report.classes,
                        total: report.classes.len(),
                        next: None,
                    },
                    Page {
                        items: &report.predicates,
                        total: report.predicates.len(),
                        next: None,
                    },
                );
                let summary = summary.with_constraints(constraints.as_ref());
                serde_json::to_writer_pretty(&mut out, &summary)?;
                writeln!(out)?;
            } else {
                print_schema(&mut out, &report)?;
                if let Some(c) = &constraints {
                    print_constraints(&mut out, c)?;
                }
            }
            out.flush()?;
            Ok(())
        }
        #[cfg(not(feature = "shacl"))]
        Cmd::Shacl { .. } => bail!("built without the `shacl` feature"),
        #[cfg(feature = "shacl")]
        Cmd::Shacl {
            cmd:
                Some(ShaclCmd::Parse {
                    files,
                    out,
                    input,
                    base,
                }),
            ..
        } => shacl_parse(&files, &out, input.as_deref(), base.as_deref()),
        #[cfg(feature = "shacl")]
        Cmd::Shacl {
            cmd: Some(ShaclCmd::Validate(args)),
            ..
        }
        | Cmd::Shacl { cmd: None, args } => {
            let ShaclValidateArgs {
                loc,
                data,
                shapes,
                graph,
                format,
                no_inferences,
                timeout,
            } = args;
            let timeout = validation_timeout(timeout);
            let fmt = shacl::ReportFormat::from_name(&format)
                .with_context(|| format!("unknown report format '{format}'"))?;
            let shapes = read_shapes(&shapes.context("--shapes is required")?)?;
            let store = open_or_load(loc, &data, opts)?;
            let graph = validation_common::GraphParam::parse(&graph)?;
            let snap = store.snapshot();
            if let validation_common::GraphParam::Named(iri) = &graph
                && !validation_common::graph_exists(&snap, iri)
            {
                bail!("no such graph: <{iri}>");
            }
            let inferred = validation_common::graph_exists(&snap, http::INFERRED_GRAPH)
                .then_some(http::INFERRED_GRAPH);
            let mut vopts = shacl::validate_options(&snap, &graph, inferred, !no_inferences)?;
            vopts.timeout = timeout;
            let report = sparkles_shacl::validate(&snap, &shapes, &vopts)?;
            let mut out = std::io::stdout().lock();
            out.write_all(&shacl::write_report(&report, fmt)?)?;
            if fmt == shacl::ReportFormat::Json {
                writeln!(out)?;
            }
            out.flush()?;
            if !report.conforms {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

/// The constraints layer of `sparkles schema`: the sources of `--shapes`, or else the
/// shapes and schemas of the database's write-time validation, if any.
fn schema_constraints(
    store: &sparkles::store::Store,
    snap: &sparkles::store::Snapshot,
    shapes: &[String],
) -> Result<Option<sparkles::schema::ConstraintsLayer>> {
    let req = http::ShapesRequest::from_values(shapes).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "shacl")]
    {
        let mut layer = sparkles::schema::ConstraintsLayer::default();
        if req.guard != Some(false) {
            #[cfg(feature = "shex")]
            if let Some(guard) = write_validation::install(store)? {
                if let Some(g) = guard.shacl() {
                    layer
                        .sources
                        .push(sparkles_shacl::constraints::guard_source(g));
                }
                if let Some(g) = guard.shex() {
                    layer
                        .sources
                        .push(sparkles_shex::constraints::guard_source(g));
                }
            }
            #[cfg(not(feature = "shex"))]
            if let Some((cfg, shapes)) = sparkles_shacl::guard::configured_shapes(store)? {
                layer
                    .sources
                    .push(sparkles_shacl::constraints::configured_source(
                        &cfg, &shapes,
                    ));
            }
            if layer.sources.is_empty() && req.guard == Some(true) {
                bail!("the database has no write-time validation");
            }
        }
        for g in req.graphs.iter().filter(|g| *g != "default") {
            if !validation_common::graph_exists(snap, g) {
                bail!("no such graph: <{g}>");
            }
        }
        if !req.graphs.is_empty() {
            layer
                .sources
                .push(sparkles_shacl::constraints::graphs_source(
                    snap,
                    &req.graphs,
                )?);
        }
        Ok((!layer.is_empty()).then_some(layer))
    }
    #[cfg(not(feature = "shacl"))]
    {
        let _ = (store, snap);
        if req.guard == Some(true) || !req.graphs.is_empty() {
            bail!("built without the `shacl` feature");
        }
        Ok(None)
    }
}

/// `sparkles schema --format text`: the constraints layer, one line per property shape.
fn print_constraints(
    out: &mut impl Write,
    layer: &sparkles::schema::ConstraintsLayer,
) -> Result<()> {
    use sparkles::schema::constraints::SourceKind;
    let short = |i: &str| {
        let xsd = "http://www.w3.org/2001/XMLSchema#";
        let sh = "http://www.w3.org/ns/shacl#";
        match (i.strip_prefix(xsd), i.strip_prefix(sh)) {
            (Some(l), _) => format!("xsd:{l}"),
            (_, Some(l)) => format!("sh:{l}"),
            _ => format!("<{i}>"),
        }
    };
    for src in &layer.sources {
        let mut from: Vec<String> = src
            .graphs
            .iter()
            .map(|g| match g.as_str() {
                "default" => "the default graph".to_string(),
                g => format!("<{g}>"),
            })
            .collect();
        if src.file {
            from.push("a shapes file".into());
        }
        let what = match src.kind {
            SourceKind::Guard => format!(
                "write-time validation ({}, threshold {})",
                src.mode.as_deref().unwrap_or("?"),
                src.threshold.as_deref().unwrap_or("?")
            ),
            SourceKind::Graphs => "shapes graphs, validated on request".to_string(),
        };
        writeln!(
            out,
            "
constraints from {what}: {} · {} shapes · {} classes",
            from.join(", "),
            src.shapes,
            src.classes.len()
        )?;
        for c in &src.classes {
            write!(out, "  <{}>", c.class)?;
            if c.closed {
                write!(out, "  closed")?;
            }
            if c.other_paths > 0 {
                write!(out, "  (+{} other paths)", c.other_paths)?;
            }
            writeln!(out)?;
            for p in &c.properties {
                writeln!(
                    out,
                    "    {}<{}>  {}  [{}]",
                    if p.inverse { "^" } else { "" },
                    p.path,
                    p.summary(short),
                    p.enforcement.name()
                )?;
            }
        }
        if src.other_targets > 0 {
            writeln!(
                out,
                "  {} shapes with other targets are not listed",
                src.other_targets
            )?;
        }
    }
    Ok(())
}

/// `sparkles schema --format text`: one line per class and per predicate.
fn print_schema(out: &mut impl Write, r: &sparkles::schema::SchemaReport) -> Result<()> {
    let s = &r.selection;
    writeln!(
        out,
        "# version {} · generation {} · computed {}",
        r.snapshot.version, r.snapshot.generation, r.snapshot.computed_at
    )?;
    writeln!(
        out,
        "# graph {} · declarations from {} ({}) · inferences {}",
        s.graph,
        s.declared_graph,
        s.declared,
        if s.reasoning { "included" } else { "excluded" }
    )?;
    let t = &r.totals;
    writeln!(
        out,
        "# {} triples · {} classes · {} predicates",
        t.triples, t.classes, t.predicates
    )?;
    for o in &r.ontology {
        let version = o.version_info.first().map(|v| v.value.as_str());
        writeln!(out, "# ontology <{}> {}", o.iri, version.unwrap_or(""))?;
    }
    writeln!(out, "\nclasses ({}):", r.classes.len())?;
    for c in &r.classes {
        write!(out, "  <{}>  instances {}", c.iri, c.observed.instances)?;
        if !c.declared.super_classes.is_empty() {
            write!(out, "  ⊑ {}", c.declared.super_classes.join(", "))?;
        }
        if c.declared.types.is_empty() {
            write!(out, "  (undeclared)")?;
        }
        writeln!(out)?;
    }
    for cycle in &r.hierarchy.cycles {
        writeln!(out, "  cycle: {}", cycle.join(" ⊑ "))?;
    }
    writeln!(out, "\npredicates ({}):", r.predicates.len())?;
    for p in &r.predicates {
        let o = &p.observed;
        let mut kinds: Vec<String> = Vec::new();
        for (name, k) in [
            ("iri", o.objects.iri),
            ("blank", o.objects.blank),
            ("triple", o.objects.triple_term),
        ] {
            if let Some(k) = k {
                kinds.push(format!("{name} {}", k.triples));
            }
        }
        for l in &o.objects.literals {
            let dt = l.datatype.rsplit(['#', '/']).next().unwrap_or(&l.datatype);
            kinds.push(format!("{dt} {}", l.triples));
        }
        writeln!(
            out,
            "  <{}>  triples {}  S {}  O {}  max/subject {}{}",
            p.iri,
            o.triples,
            o.distinct_subjects,
            o.distinct_objects,
            o.max_per_subject,
            if kinds.is_empty() {
                String::new()
            } else {
                format!("  [{}]", kinds.join(", "))
            }
        )?;
        if let Some(classes) = &o.subject_classes {
            let mut parts: Vec<String> = classes
                .iter()
                .map(|c| format!("<{}> {}", c.class, c.triples))
                .collect();
            if let Some(u) = o.untyped_subjects.filter(|u| u.triples > 0) {
                parts.push(format!("untyped {}", u.triples));
            }
            writeln!(out, "    subjects: {}", parts.join(", "))?;
        }
    }
    Ok(())
}

/// `sparkles infer --why`: the derivation trees of a triple, as text or JSON. Exits with
/// 1 when no derivation is found and 2 when the search passes its limits.
#[cfg(feature = "reasoning")]
#[allow(clippy::too_many_arguments)]
fn explain_cli(
    loc: &std::path::Path,
    text: &str,
    mode: &str,
    source: Option<&str>,
    profile: Option<&str>,
    max_trees: usize,
    max_depth: u32,
    max_missing: usize,
    max_hypotheses: usize,
    timeout: Option<f64>,
    format: &str,
) -> Result<()> {
    use sparkles::reasoning::explain as ex;
    if !(1..=ex::MAX_TREES).contains(&max_trees) {
        eprintln!("error: --max-trees must be between 1 and {}", ex::MAX_TREES);
        std::process::exit(2);
    }
    if !(1..=ex::MAX_DEPTH).contains(&max_depth) {
        eprintln!("error: --max-depth must be between 1 and {}", ex::MAX_DEPTH);
        std::process::exit(2);
    }
    if !loc.join("CURRENT").exists() {
        bail!("{} is not a Sparkles database (no CURRENT)", loc.display());
    }
    let ds = sparkles::Dataset::open(loc)?;
    let prefixes: Vec<(String, String)> = ds.prefixes().into_iter().collect();
    let triple = ex::triple_from_text(text, &prefixes)?;
    let term = ex::term_json;
    let request = serde_json::json!({"triple":{"s":term(&triple[0]),"p":term(&triple[1]),"o":term(&triple[2])},
        "mode":mode,"source":source,"profile":profile,"maxTrees":max_trees,"maxDepth":max_depth,
        "maxMissing":max_missing,"maxHypotheses":max_hypotheses});
    let (mut req, _, _) = ex::request_from_json(&request)?;
    req.timeout = match timeout {
        None => None,
        Some(t) => match std::time::Duration::try_from_secs_f64(t) {
            Ok(d) if t > 0.0 => Some(d),
            _ => {
                eprintln!("error: --timeout must be a positive number of seconds");
                std::process::exit(2);
            }
        },
    };
    let e = match ds.reasoning().explain(&req) {
        Ok(e) => e,
        Err(sparkles::Error::Component(c)) if c.code == ex::REASONING_BUDGET => {
            eprintln!("error: {}", c.message);
            std::process::exit(2);
        }
        Err(e) => return Err(e.into()),
    };
    let found = ex::explanation_json(&e)["entailed"] == true || mode == "whyNot";
    if format == "json" {
        println!(
            "{}",
            serde_json::to_string_pretty(&ex::explanation_json(&e))?
        );
    } else {
        print!("{}", ex::explanation_text(&e, &prefixes));
    }
    if !found {
        std::process::exit(1);
    }
    Ok(())
}

/// `sparkles infer --status`.
#[cfg(feature = "reasoning")]
fn print_reasoning_status(loc: &std::path::Path, store: &Store, format: &str) -> Result<()> {
    let info = state::read_reasoning_file(loc);
    if format == "json" {
        let j = match &info {
            Some(i) => reasoning::status_value(i, store, serde_json::json!({ "enabled": false })),
            None => serde_json::json!({ "reasoning": null, "head": store.head_commit().seq }),
        };
        println!("{}", serde_json::to_string_pretty(&j)?);
        return Ok(());
    }
    let head = store.head_commit().seq;
    let Some(info) = info else {
        println!("no materialized inferences (head commit {head})");
        return Ok(());
    };
    let f = reasoning::freshness(&info, store, head);
    println!("profile         {}", info.profile);
    println!("inferred        {}", info.inferred);
    println!("at              {}", info.at);
    println!(
        "commit          {}",
        info.commit.map_or("unknown".to_string(), |c| c.to_string())
    );
    println!("head            {head}");
    let state = match (f.stale, f.commits_since) {
        (Some(false), n) => reasoning::up_to_date(n),
        (Some(true), Some(n)) => {
            format!("STALE ({n} commit{} since)", if n == 1 { "" } else { "s" })
        }
        (Some(true), None) => format!("STALE ({})", f.reason.unwrap_or_default()),
        (None, _) => format!("freshness unknown ({})", f.reason.unwrap_or_default()),
    };
    println!("status          {state}");
    for w in &info.warnings {
        println!("warning         {w}");
    }
    Ok(())
}

/// SIGINT (Ctrl-C) or, on Unix, SIGTERM.
/// The `--dataset` of a remote command (`--server` without `--loc`).
/// The dataset of a `--server` command, with the global `--branch` in the path form
/// (`ds@branch`) that every dataset endpoint takes.
fn remote_dataset(server: Option<&str>, dataset: Option<&str>) -> Result<String> {
    if server.is_none() {
        bail!("give --loc (a local database) or --server URL --dataset NAME");
    }
    let ds = dataset.context("--dataset NAME is required with --server")?;
    Ok(branch_cmd::remote_name(ds))
}

#[cfg(not(feature = "auth"))]
fn no_remote<T>(_: &str, _: bool) -> Result<T> {
    bail!("--server: built without the remote client (cargo feature \"auth\")")
}

/// `serve --unix-socket`: remove a stale socket, bind, and allow owner and group
/// (mode 0660).
#[cfg(unix)]
fn bind_unix(path: &std::path::Path) -> Result<tokio::net::UnixListener> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if let Ok(m) = std::fs::symlink_metadata(path) {
        if !m.file_type().is_socket() {
            bail!("{} exists and is not a socket", path.display());
        }
        std::fs::remove_file(path)?;
    }
    let l = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    Ok(l)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Text form of a diagnostics report.
#[cfg(feature = "reasoning")]
fn print_diagnostics(r: &sparkles_reasoner::diagnostics::DiagnosticsReport, j: &serde_json::Value) {
    use sparkles_reasoner::diagnostics::{Basis, CheckStatus, Severity};
    for f in &r.findings {
        let sev = if f.severity == Severity::Warning {
            " [warning]"
        } else {
            ""
        };
        let basis = if f.basis == Basis::UsesInferences {
            " (uses inferences)"
        } else {
            ""
        };
        println!("{:<14} {}{sev}{basis}", f.rule, f.message);
    }
    for c in &r.checks {
        match c.status {
            CheckStatus::Truncated => println!(
                "{}: the first {} findings are shown; raise --limit for more",
                c.id, c.findings
            ),
            CheckStatus::Timeout => println!("{}: timed out", c.id),
            CheckStatus::Error => println!(
                "{}: error: {}",
                c.id,
                c.error.as_deref().unwrap_or_default()
            ),
            _ => {}
        }
    }
    let inf = &j["scope"]["inferences"];
    let fresh = inf["stale"].as_bool() == Some(false);
    if inf["included"] == true
        && !fresh
        && r.findings.iter().any(|f| f.basis == Basis::UsesInferences)
    {
        println!(
            "note: the inferences are not known to be up to date; findings marked (uses inferences) may be outdated"
        );
    }
    if !r.graphs.is_empty() {
        println!("checked graphs: {}", r.graphs.join(", "));
    }
    let n = r.findings.len();
    let checks = r.checks.len();
    println!(
        "{}{} ({checks} check{}; this is not a full OWL consistency check)",
        r.status.name(),
        if n > 0 {
            format!(": {n} finding{}", if n == 1 { "" } else { "s" })
        } else {
            String::new()
        },
        if checks == 1 { "" } else { "s" }
    );
}

/// The dataset of an existing database directory, set up as the server sets it up
/// (`sparkles::Dataset::open_with`). A directory that is not a database is an error,
/// and nothing is created.
pub(crate) fn open_dataset(loc: &std::path::Path, opts: StoreOptions) -> Result<sparkles::Dataset> {
    if !loc.join("CURRENT").exists() {
        bail!("{} is not a database directory", loc.display());
    }
    Ok(sparkles::Dataset::open_with(loc, opts)?)
}

/// A database directory, or the given files loaded into an in-memory store.
fn open_or_load(
    loc: Option<PathBuf>,
    data: &[PathBuf],
    opts: StoreOptions,
) -> Result<branch_cmd::Db> {
    Ok(match loc {
        Some(l) => branch_cmd::open_db(&l, opts)?,
        None => {
            if branch_cmd::branch().is_some() {
                bail!("--branch needs a database (--loc)");
            }
            let s = Store::in_memory(opts);
            let sources = data
                .iter()
                .map(|f| Source::from_path(f, None))
                .collect::<Result<Vec<_>, _>>()?;
            if !sources.is_empty() {
                s.load(&sources)?;
            }
            s.into()
        }
    })
}

/// `sparkles schema --draft-shapes` arguments.
struct SchemaDraftArgs {
    graph: String,
    format: String,
    timeout: Option<f64>,
    max_entries: usize,
    support: f64,
    closed: bool,
    max_in: usize,
    max_count: u64,
    max_inverse: usize,
    classes: Vec<String>,
    min_instances: u64,
    with_inferences: bool,
}

/// `sparkles schema --draft-shapes`: SHACL shapes, a ShEx schema or the JSON draft.
/// Exit with status 2 on a budget error of the schema API.
fn schema_budget<T>(r: Result<T, sparkles::schema::SchemaError>) -> Result<T> {
    use sparkles::schema::SchemaError;
    match r {
        Ok(x) => Ok(x),
        Err(e @ (SchemaError::Timeout { .. } | SchemaError::TooManyEntries { .. })) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
        Err(e) => Err(e.into()),
    }
}

/// `sparkles schema --profiles`.
fn schema_profiles(
    snap: &Arc<sparkles::store::Snapshot>,
    schema: sparkles::schema::SchemaOptions,
    classes: Vec<String>,
    format: &str,
) -> Result<()> {
    let json = match format {
        "json" => true,
        "text" => false,
        f => bail!("unknown format '{f}' with --profiles (text or json)"),
    };
    let mut iris = Vec::new();
    for c in classes {
        let iri = c.trim().trim_start_matches('<').trim_end_matches('>');
        oxrdf::NamedNode::new(iri).with_context(|| format!("--class {iri}"))?;
        iris.push(iri.to_string());
    }
    let opts = sparkles::schema::ProfileOptions {
        schema,
        classes: iris,
    };
    let p = schema_budget(sparkles::schema::profiles(snap, &opts))?;
    let mut out = std::io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut out, &p)?;
        writeln!(out)?;
    } else {
        let short = |iri: &str| iri.rsplit(['#', '/']).next().unwrap_or(iri).to_string();
        writeln!(
            out,
            "# version {} · commit {} · graph {} · inferences {}",
            p.snapshot.version,
            p.snapshot.commit,
            p.selection.graph,
            if p.selection.reasoning {
                "included"
            } else {
                "excluded"
            }
        )?;
        for c in &p.classes {
            writeln!(out, "\n<{}>  instances {}", c.class, c.instances)?;
            for x in &c.properties {
                let mut kinds: Vec<String> = Vec::new();
                for (name, n) in [
                    ("iri", x.objects.iri),
                    ("blank", x.objects.blank),
                    ("triple", x.objects.triple_term),
                ] {
                    if n > 0 {
                        kinds.push(format!("{name} {n}"));
                    }
                }
                for l in &x.objects.literals {
                    kinds.push(format!("{} {}", short(&l.datatype), l.triples));
                }
                let classes: Vec<String> = x
                    .object_classes
                    .iter()
                    .take(5)
                    .map(|k| format!("{} {}", short(&k.class), k.triples))
                    .collect();
                write!(
                    out,
                    "  <{}>  instances {}/{}  triples {}  values {}..{}  {}",
                    x.predicate,
                    x.instances,
                    c.instances,
                    x.triples,
                    x.min_per_instance,
                    x.max_per_instance,
                    kinds.join(", ")
                )?;
                if !classes.is_empty() {
                    write!(out, "  → {}", classes.join(", "))?;
                }
                writeln!(out)?;
            }
            for i in &c.incoming {
                writeln!(
                    out,
                    "  ← <{}>  triples {}  instances {}",
                    i.predicate, i.triples, i.instances
                )?;
            }
        }
    }
    out.flush()?;
    Ok(())
}

/// `sparkles schema --diff FROM [--to TO]`.
fn schema_diff(
    store: &sparkles::store::Store,
    opts: &sparkles::schema::SchemaOptions,
    from: &str,
    to: Option<&str>,
    format: &str,
) -> Result<()> {
    use sparkles::history::{At, HistoryOptions};
    let json = match format {
        "json" => true,
        "text" => false,
        f => bail!("unknown format '{f}' with --diff (text or json)"),
    };
    let at = |s: &str| s.parse::<At>().map_err(anyhow::Error::from);
    let (from, to) = (at(from)?, to.map(at).transpose()?.unwrap_or(At::Head));
    let ho = HistoryOptions {
        cancel: None,
        deadline: opts.deadline,
    };
    let (a, _) = store.snapshot_at(&from, &ho)?;
    let (b, _) = store.snapshot_at(&to, &ho)?;
    let ra = schema_budget(sparkles::schema::discover(&a, opts))?;
    let rb = schema_budget(sparkles::schema::discover(&b, opts))?;
    let d = sparkles::schema::compare(&ra, &rb);
    let mut out = std::io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut out, &d)?;
        writeln!(out)?;
    } else {
        out.write_all(sparkles::schema::diff_text(&d).as_bytes())?;
    }
    out.flush()?;
    Ok(())
}

fn schema_draft(
    loc: Option<PathBuf>,
    data: &[PathBuf],
    opts: StoreOptions,
    a: SchemaDraftArgs,
) -> Result<()> {
    use sparkles::schema::draft::{DraftOptions, TRACKED_VALUES, default_base};
    use sparkles::schema::{GraphSelection, SchemaError, SchemaOptions};
    #[derive(PartialEq)]
    enum Out {
        Turtle,
        Shaclc,
        ShexC,
        Json,
    }
    let out = match a.format.as_str() {
        "turtle" | "text" => Out::Turtle,
        "shaclc" => Out::Shaclc,
        "shexc" => Out::ShexC,
        "json" => Out::Json,
        f => bail!("unknown format '{f}' with --draft-shapes (turtle, shaclc, shexc or json)"),
    };
    if !(a.support > 0.0 && a.support <= 1.0) {
        bail!("--support must be in (0, 1]");
    }
    if a.max_in > TRACKED_VALUES {
        bail!("--max-in must be at most {TRACKED_VALUES}");
    }
    if a.max_inverse > sparkles::schema::draft::MAX_INVERSE_LIMIT {
        bail!(
            "--max-inverse must be at most {}",
            sparkles::schema::draft::MAX_INVERSE_LIMIT
        );
    }
    let name = loc
        .as_deref()
        .and_then(|l| l.file_name())
        .map_or_else(|| "data".to_string(), |f| f.to_string_lossy().into_owned());
    let store = open_or_load(loc, data, opts)?;
    let mut prefixes = sparkles::io::standard_prefixes();
    prefixes.extend(store.prefixes());
    let classes = a
        .classes
        .iter()
        .map(|c| {
            let iri = c.trim().trim_start_matches('<').trim_end_matches('>');
            oxrdf::NamedNode::new(iri)
                .map(|n| n.into_string())
                .map_err(|e| anyhow::anyhow!("--class {c}: {e}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let dopts = DraftOptions {
        schema: SchemaOptions {
            graph: GraphSelection::parse(&a.graph).map_err(anyhow::Error::msg)?,
            inferred_graph: Some(http::INFERRED_GRAPH.to_string()),
            include_inferred: a.with_inferences,
            deadline: a
                .timeout
                .map(|t| Instant::now() + Duration::from_secs_f64(t)),
            max_entries: a.max_entries,
            ..Default::default()
        },
        base: default_base(&name),
        dataset: name,
        support: a.support,
        classes,
        min_instances: a.min_instances,
        max_in: a.max_in,
        max_count: a.max_count,
        max_inverse: a.max_inverse,
        closed: a.closed,
        prefixes: prefixes.into_iter().collect(),
    };
    let draft = match sparkles::schema::draft_shapes(&store.snapshot(), &dopts) {
        Ok(d) => d,
        Err(e @ (SchemaError::Timeout { .. } | SchemaError::TooManyEntries { .. })) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
        Err(e) => return Err(e.into()),
    };
    let mut w = std::io::stdout().lock();
    match out {
        Out::Turtle => w.write_all(draft.shacl.as_bytes())?,
        Out::Shaclc => w.write_all(draft.shaclc.as_bytes())?,
        Out::ShexC => {
            w.write_all(draft.shex.as_bytes())?;
            writeln!(
                w,
                "\n# Shape map:\n# {}",
                draft.shape_map.replace('\n', "\n# ")
            )?;
        }
        Out::Json => {
            serde_json::to_writer_pretty(&mut w, &draft)?;
            writeln!(w)?;
        }
    }
    w.flush()?;
    Ok(())
}

/// The text of a shapes file (`-` for stdin), decompressed, with its syntax and the
/// base IRI of its location.
#[cfg(feature = "shacl")]
fn read_shapes_text(
    path: &std::path::Path,
) -> Result<(String, sparkles_shacl::ShapesSyntax, Option<String>)> {
    use std::io::Read;
    if path.as_os_str() == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("reading stdin")?;
        return Ok((text, sparkles_shacl::ShapesSyntax::default(), None));
    }
    // `.shaclc` and `.shc` are SHACLC; other names as for RDF files, Turtle by default
    let (format, _) = sparkles_shacl::ShapesSyntax::from_path(path).unwrap_or_default();
    let codec = Source::from_path(path, None)
        .and_then(|s| s.codec())
        .unwrap_or_default();
    let raw = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let mut text = String::new();
    codec
        .reader(&raw[..], None)?
        .read_to_string(&mut text)
        .with_context(|| format!("reading {} ({codec})", path.display()))?;
    let base = std::path::absolute(path)
        .ok()
        .map(|p| format!("file://{}", p.display()));
    Ok((text, format, base))
}

#[cfg(feature = "shacl")]
fn read_shapes(path: &std::path::Path) -> Result<sparkles_shacl::Shapes> {
    let (text, format, base) = read_shapes_text(path)?;
    sparkles_shacl::Shapes::parse(&text, format, base.as_deref())
        .with_context(|| format!("reading shapes from {}", path.display()))
}

/// `sparkles shacl parse`: each file read, checked as SHACL and written in `out`.
#[cfg(feature = "shacl")]
fn shacl_parse(
    files: &[PathBuf],
    out: &str,
    input: Option<&str>,
    base: Option<&str>,
) -> Result<()> {
    use sparkles_shacl::ShapesSyntax;
    use sparkles_shacl::syntax::{read_document, to_turtle};
    let to = ShapesSyntax::from_name(out).with_context(|| {
        format!("unknown output syntax '{out}' (shaclc, turtle, nt, jsonld or rdfxml)")
    })?;
    let from = input
        .map(|i| ShapesSyntax::from_name(i).with_context(|| format!("unknown input syntax '{i}'")))
        .transpose()?;
    let mut w = std::io::stdout().lock();
    for f in files {
        let (text, syntax, file_base) = read_shapes_text(f)?;
        let syntax = from.unwrap_or(syntax);
        // a SHACLC document without BASE would name its base as the ontology
        // (`<base> a owl:Ontology`), so the file's location is not its base
        let file_base = file_base.filter(|_| syntax != ShapesSyntax::Compact);
        let what = || format!("reading shapes from {}", f.display());
        let mut doc =
            read_document(&text, syntax, base.or(file_base.as_deref())).with_context(what)?;
        // SHACLC's predeclared prefixes, for the other syntaxes (only those used are written)
        for (p, ns) in [
            ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
            ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
            ("sh", "http://www.w3.org/ns/shacl#"),
            ("xsd", "http://www.w3.org/2001/XMLSchema#"),
        ] {
            if !doc.prefixes.iter().any(|(q, n)| q == p || n == ns) {
                doc.prefixes.push((p.to_string(), ns.to_string()));
            }
        }
        // well-formed SHACL, as Jena's `shacl parse` checks
        sparkles_shacl::Shapes::from_graph(doc.graph.clone()).with_context(what)?;
        let printed = match to {
            ShapesSyntax::Compact => sparkles_shacl::compact::write(&doc.graph, &doc.prefixes)
                .with_context(|| format!("{} has no SHACLC form", f.display()))?,
            ShapesSyntax::Rdf(sparkles::io::RdfFormat::Turtle) => {
                to_turtle(&doc.graph, &doc.prefixes)?
            }
            ShapesSyntax::Rdf(format) => {
                let mut s = oxrdfio::RdfSerializer::from_format(format).for_writer(Vec::new());
                for t in doc.graph.iter() {
                    s.serialize_triple(t)?;
                }
                String::from_utf8(s.finish()?)?
            }
        };
        if files.len() > 1 {
            writeln!(w, "# {}", f.display())?;
        }
        w.write_all(printed.as_bytes())?;
        if !printed.ends_with('\n') {
            writeln!(w)?;
        }
    }
    w.flush()?;
    Ok(())
}

/// Each operator of plan `p` with its depth, in tree order, without recursion, since a
/// plan nests up to `MAX_PLAN_DEPTH` levels.
fn plan_walk(
    p: &sparkles::sparql::PlanInfo,
    mut f: impl FnMut(&sparkles::sparql::PlanInfo, usize),
) {
    let mut todo = vec![(p, 0)];
    while let Some((p, depth)) = todo.pop() {
        f(p, depth);
        todo.extend(p.children.iter().rev().map(|c| (c, depth + 1)));
    }
}

fn print_plan(p: &sparkles::sparql::PlanInfo) {
    plan_walk(p, |p, depth| {
        println!(
            "{}{} {}  [est {} rows, cost {}]",
            "  ".repeat(depth),
            p.operator,
            p.description,
            p.estimated_rows,
            p.estimated_cost
        )
    });
}

fn print_plan_stderr(p: &sparkles::sparql::PlanInfo) {
    plan_walk(p, |p, depth| {
        eprintln!(
            "{}{} {}  [{} rows (est {}), {:.2} ms]",
            "  ".repeat(depth),
            p.operator,
            p.description,
            p.actual_rows,
            p.estimated_rows,
            p.time_ms
        )
    });
}

/// Jena-style text table (`ResultSetFormatter.out`).
fn print_table(
    r: &sparkles::sparql::QueryResult,
    store: &Store,
    out: &mut impl Write,
) -> Result<()> {
    if r.kind == QueryKind::Ask {
        tools::table::write_boolean(r.boolean, out)?;
        return Ok(());
    }
    tools::table::write_table(r.variables(), r.rows()?.iter(), &store.prefixes(), out)?;
    Ok(())
}

/// Whether persistent stores group commits: on unless `--no-group-commit` is given or
/// `SPARKLES_GROUP_COMMIT` is `off`, `false`, `no` or `0`. `on`, `true`, `yes`, `1` and an
/// empty value keep it on. Any other value keeps it on too, with a warning to log, so a
/// typo in an attempt to turn it off is not silent.
fn group_commit_setting(no_flag: bool, env: Option<String>) -> (bool, Option<String>) {
    let v = env.as_deref().map(|v| v.trim().to_ascii_lowercase());
    let (on, warning) = match v.as_deref() {
        None | Some("" | "on" | "true" | "yes" | "1") => (true, None),
        Some("off" | "false" | "no" | "0") => (false, None),
        Some(_) => {
            let v = env.as_deref().unwrap_or_default();
            (
                true,
                Some(if no_flag {
                    format!(
                        "SPARKLES_GROUP_COMMIT={v} is not recognised and is ignored; --no-group-commit turns group commit off"
                    )
                } else {
                    format!(
                        "SPARKLES_GROUP_COMMIT={v} is not recognised, so group commit stays on; use off to turn it off"
                    )
                }),
            )
        }
    };
    (on && !no_flag, warning)
}

#[cfg(test)]
mod spill_options_tests {
    use super::*;

    /// A directory for the test's spill files on a file system that spill accepts: the
    /// temporary directory, unless it is tmpfs or ramfs, and otherwise the crate's own
    /// directory.
    fn disk_tempdir() -> Option<tempfile::TempDir> {
        let on_disk = |d: &std::path::Path| {
            !sparkles::disk::special_file_system(d)
                .ok()
                .flatten()
                .is_some_and(sparkles::disk::in_memory_file_system)
        };
        let base = [std::env::temp_dir(), env!("CARGO_MANIFEST_DIR").into()]
            .into_iter()
            .find(|d| on_disk(d))?;
        Some(tempfile::tempdir_in(base).unwrap())
    }

    #[test]
    fn a_relative_spill_dir_that_does_not_exist_measures_the_working_directory() {
        let cwd = std::env::current_dir().unwrap();
        let capacity =
            |free: std::io::Result<u64>| free.map_or(16 << 30, |free| (free / 4).min(64 << 30));
        let relative = std::path::Path::new("no-such-spill-dir/below");
        assert!(!relative.exists());
        // other tests write to the same file system meanwhile, so the free space can move
        // between the two measurements by a little
        let before = capacity(sparkles::disk::free_bytes(&cwd));
        let got = default_spill_capacity(relative);
        let after = capacity(sparkles::disk::free_bytes(&cwd));
        let slack = 64 << 20;
        assert!(
            got + slack >= before.min(after) && got <= before.max(after) + slack,
            "{got} is not near {before} or {after}"
        );
    }

    #[test]
    fn spill_that_cannot_be_used_fails_the_start() {
        let Some(tmp) = disk_tempdir() else {
            eprintln!("skipped: no temporary directory outside tmpfs or ramfs");
            return;
        };
        let dir = tmp.path().join("spill");
        let error = open_spill(&dir, Some(0), 0, 0, false).unwrap_err();
        assert!(error.to_string().contains("--spill-max-mb"), "{error}");
        let error = open_spill(&dir, Some(u64::MAX >> 4), 0, 0, false).unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");
        // A path below a file.
        let file = tmp.path().join("file");
        std::fs::write(&file, b"").unwrap();
        assert!(open_spill(&file.join("spill"), Some(64), 0, 0, false).is_err());
        let spill = open_spill(&dir, None, 0, 0, false).unwrap();
        assert!(spill.capacity() > 0);
        drop(spill);
        // A file system that keeps its files in memory.
        let shm = std::path::Path::new("/dev/shm");
        if sparkles::disk::special_file_system(shm).ok().flatten() == Some("tmpfs") {
            let tmp = tempfile::tempdir_in(shm).unwrap();
            let error = open_spill(&tmp.path().join("spill"), Some(64), 0, 0, false).unwrap_err();
            assert!(error.to_string().contains("tmpfs"), "{error}");
        }
    }
}

#[cfg(test)]
mod group_options_tests {
    use super::*;
    #[test]
    fn group_commit_is_on_by_default_and_turned_off_by_flag_or_variable() {
        // The complete CLI parser needs the same stack as the server workers,
        // rather than the test harness's smaller default thread stack.
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(|| {
                let default = Cli::try_parse_from(["sparkles", "serve"]).unwrap();
                assert!(!default.no_group_commit);
                let off = Cli::try_parse_from(["sparkles", "--no-group-commit", "serve"]).unwrap();
                assert!(off.no_group_commit);
                let after =
                    Cli::try_parse_from(["sparkles", "serve", "--no-group-commit"]).unwrap();
                assert!(after.no_group_commit);
                // the experimental opt-in is gone, now that grouping is the default
                assert!(
                    Cli::try_parse_from(["sparkles", "--experimental-group-commit", "serve"])
                        .is_err()
                );
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(group_commit_setting(false, None), (true, None));
        assert_eq!(group_commit_setting(true, None), (false, None));
        for v in ["off", "OFF", "false", "no", " 0 "] {
            assert_eq!(
                group_commit_setting(false, Some(v.into())),
                (false, None),
                "{v}"
            );
        }
        for v in ["on", "1", "true", "yes", ""] {
            assert_eq!(
                group_commit_setting(false, Some(v.into())),
                (true, None),
                "{v}"
            );
        }
        assert_eq!(group_commit_setting(true, Some("on".into())), (false, None));
        // an unrecognised value keeps the default and says so
        for v in ["disabled", "none", "of"] {
            let (on, warning) = group_commit_setting(false, Some(v.into()));
            assert!(on, "{v}");
            assert!(warning.is_some_and(|w| w.contains(v)), "{v}");
        }
        // with the flag the warning does not claim that grouping stays on
        let (on, warning) = group_commit_setting(true, Some("disabled".into()));
        assert!(!on);
        let warning = warning.unwrap();
        assert!(
            warning.contains("--no-group-commit") && !warning.contains("stays on"),
            "{warning}"
        );
    }
}

/// `sparkles stats --patterns`: the predicate patterns of the current generation.
fn print_patterns(s: &sparkles::store::Snapshot) -> anyhow::Result<()> {
    use sparkles::patterns::Scope;
    let g = &s.generation;
    println!("\npredicate patterns:");
    let Some(file) = g.patterns.file.as_ref() else {
        let why = g.patterns.missing.as_deref().unwrap_or("none");
        println!("  none: {why}");
        return Ok(());
    };
    let index = g.disk_bytes().max(1);
    println!(
        "  size          {:.1} MiB ({:.2}% of the index)",
        file.bytes() as f64 / (1 << 20) as f64,
        file.bytes() as f64 * 100.0 / index as f64
    );
    for scope in Scope::ALL {
        let Some(t) = file.table(scope) else { continue };
        let n = t.patterns();
        let subjects = t.subjects();
        println!(
            "  {:<13} {n} patterns, {subjects} subjects ({:.1} per pattern), {} predicates",
            format!("{} table", scope.name()),
            subjects as f64 / n.max(1) as f64,
            t.predicates()
        );
        let mut buf = Vec::new();
        for pid in 0..n.min(5) as u32 {
            t.pattern(pid, &mut buf)?;
            println!(
                "    pattern {pid:<4} {} subjects, {} predicates",
                t.pattern_subjects(pid),
                buf.len()
            );
        }
    }
    Ok(())
}

/// The options of `sparkles query` with its `--reasoning` (`materialized`, `demand`,
/// `auto` or `false`, else the database's query-time default), `--profile`, `--rules`
/// and `--max-derived` (spec F17).
fn query_reasoning_options(
    ds: &sparkles::Dataset,
    qopts: QueryOptions,
    reasoning: Option<&str>,
    profile: Option<String>,
    rules: Option<PathBuf>,
    max_derived: Option<usize>,
) -> Result<QueryOptions> {
    use sparkles::reasoning::ReasoningMode;
    let mode = match reasoning {
        // the database's query-time setting names the mode of a query that names none
        None => ds.default_reasoning_mode(),
        Some(name) => match ReasoningMode::parse(name) {
            None => {
                bail!("--reasoning must be materialized, demand, auto or false, not {name}")
            }
            Some(mode) => mode,
        },
    };
    let mut qopts = qopts;
    match mode {
        ReasoningMode::Demand(_) | ReasoningMode::Auto(_) => {
            #[cfg(feature = "reasoning")]
            {
                let profile = match (profile, rules) {
                    (_, Some(f)) => Some(sparkles_reasoner::Profile::Rules(
                        std::fs::read_to_string(&f)
                            .with_context(|| format!("--rules {}", f.display()))?,
                    )),
                    (Some(p), None) => Some(p.parse::<sparkles_reasoner::Profile>()?),
                    (None, None) => None,
                };
                let demand = sparkles::reasoning::Demand {
                    profile,
                    // zero lifts the limit
                    max_derived: max_derived.map(|n| if n == 0 { usize::MAX } else { n }),
                };
                let mode = match mode {
                    ReasoningMode::Auto(_) => ReasoningMode::Auto(demand),
                    _ => ReasoningMode::Demand(demand),
                };
                ds.inference_view(mode)?.apply(&mut qopts);
                Ok(qopts)
            }
            #[cfg(not(feature = "reasoning"))]
            {
                let _ = (ds, profile, rules, max_derived);
                bail!("built without the `reasoning` feature")
            }
        }
        mode => {
            if mode == ReasoningMode::Materialized
                && (profile.is_some() || rules.is_some() || max_derived.is_some())
            {
                bail!("--profile, --rules and --max-derived need --reasoning demand or auto");
            }
            ds.stored_inference_view(mode.reads_inferences())
                .apply(&mut qopts);
            Ok(qopts)
        }
    }
}

#[cfg(feature = "reasoning")]
#[allow(clippy::too_many_arguments)]
fn entailment_diff_cli(
    loc: &std::path::Path,
    range: &str,
    options: StoreOptions,
    profile: Option<&str>,
    rules: Option<&std::path::Path>,
    vocab: &[String],
    geo: bool,
    data_graphs: &[String],
    ontology_graphs: &[String],
    imports: Option<&str>,
    location_mapping: Option<&std::path::Path>,
    threads: Option<usize>,
    max_inferred: usize,
    timeout: Option<f64>,
    format: &str,
) -> Result<()> {
    use sparkles::reasoning::analysis::AnalysisProgram;
    use sparkles::reasoning::diff::DiffRequest;
    use sparkles_reasoner::{GraphRef, Inputs, Profile};
    let (from, to) = range
        .split_once("..")
        .filter(|(from, to)| !from.is_empty() && !to.is_empty())
        .context("--diff needs FROM..TO")?;
    if !loc.join("CURRENT").exists() {
        bail!("{} is not a Sparkles database (no CURRENT)", loc.display());
    }
    let (dataset, _keep_main) = branch_cmd::open_db(loc, options)?.into_dataset();
    let mut request = DiffRequest::new(from, to);
    request.analysis.threads = threads;
    request.analysis.max_inferred = Some(no_limit_if_zero(max_inferred));
    request.analysis.timeout = timeout
        .map(|seconds| {
            if !seconds.is_finite() || seconds <= 0.0 {
                bail!("--timeout must be a positive number of seconds");
            }
            Ok(Duration::try_from_secs_f64(seconds)?)
        })
        .transpose()?;
    let record = dataset.reasoning().record();
    let explicit = profile.is_some()
        || rules.is_some()
        || !vocab.is_empty()
        || geo
        || !data_graphs.is_empty()
        || !ontology_graphs.is_empty()
        || imports.is_some()
        || location_mapping.is_some();
    if explicit {
        let profile = match (rules, profile) {
            (Some(file), _) => Profile::Rules(std::fs::read_to_string(file)?),
            (None, Some(name)) => name.parse()?,
            _ => record
                .as_ref()
                .map(|record| record.profile())
                .transpose()?
                .unwrap_or(Profile::Rdfs),
        };
        let extras = if !vocab.is_empty() || geo {
            sparkles_reasoner::Extras::parse(vocab, geo)?
        } else {
            record
                .as_ref()
                .filter(|record| record.profile == profile.name())
                .map(|record| record.extras())
                .transpose()?
                .unwrap_or_default()
        };
        let mut inputs = record
            .as_ref()
            .map(|record| record.run_inputs())
            .transpose()?
            .unwrap_or_else(Inputs::default);
        if !data_graphs.is_empty() {
            inputs.data_graphs = data_graphs
                .iter()
                .map(|graph| GraphRef::parse(graph).map_err(anyhow::Error::msg))
                .collect::<Result<_>>()?;
        }
        if !ontology_graphs.is_empty() {
            inputs.ontology_graphs = ontology_graphs
                .iter()
                .map(|graph| GraphRef::parse(graph).map_err(anyhow::Error::msg))
                .collect::<Result<_>>()?;
        }
        if let Some(mode) = imports {
            inputs.imports = mode.parse().map_err(anyhow::Error::msg)?;
        }
        if let Some(file) = location_mapping {
            let (format, _) =
                sparkles::io::format_for_path(file).context("unknown location mapping format")?;
            inputs.location_mapping =
                sparkles_reasoner::LocationMapping::from_jena(&std::fs::read(file)?, format)?;
        }
        request.analysis.program = Some(AnalysisProgram {
            profile,
            extras,
            inputs,
        });
    }
    request.all_changes = matches!(format, "turtle" | "trig" | "patch");
    if request.all_changes {
        request.sample_limit = 100_000;
    }
    let result = dataset.reasoning().diff_admitted(&request)?;
    match format {
        "json" => println!("{}", serde_json::to_string_pretty(&result.to_json())?),
        "turtle" | "trig" => print!("{}", result.to_trig()?),
        "patch" => print!("{}", result.to_patch()?),
        "text" => {
            println!(
                "{} inferred triples added, {} removed",
                result.added, result.removed
            );
            for (marker, rows) in [("+", &result.added_triples), ("-", &result.removed_triples)] {
                for [s, p, o] in rows {
                    println!("{marker} {s} {p} {o} .");
                }
            }
            for finding in &result.new_findings {
                println!(
                    "new inconsistency check {} at {}: {}",
                    finding.check, finding.focus, finding.message
                );
            }
            if result.sample_truncated {
                println!("the displayed triple samples are truncated");
            }
            if !result.findings_complete {
                println!("new-finding checks are incomplete");
            }
        }
        _ => bail!("unknown diff format {format}: text, json, turtle, trig or patch"),
    }
    Ok(())
}

#[cfg(any(feature = "reasoning", feature = "shacl"))]
fn validation_timeout(seconds: Option<f64>) -> Option<Duration> {
    seconds.map(|seconds| {
        if let Ok(duration) = Duration::try_from_secs_f64(seconds)
            && Instant::now().checked_add(duration).is_some()
        {
            return duration;
        }
        eprintln!("error: --timeout must be a finite, representable number of nonnegative seconds");
        std::process::exit(2)
    })
}

/// Reject nonfinite, rounded-to-zero and unrepresentable server timer durations.
fn parse_stream_timeout(text: &str) -> std::result::Result<Duration, String> {
    let seconds: f64 = text
        .parse()
        .map_err(|_| "expected positive seconds".to_owned())?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err("expected finite positive seconds".into());
    }
    let duration = Duration::try_from_secs_f64(seconds).map_err(|e| e.to_string())?;
    if duration.is_zero() || std::time::Instant::now().checked_add(duration).is_none() {
        return Err("stream timeout is not representable".into());
    }
    Ok(duration)
}

#[cfg(test)]
mod infer_cli_tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn legacy_and_explicit_infer_parsing() {
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(|| {
                let legacy = Cli::try_parse_from([
                    "sparkles",
                    "infer",
                    "--log-format",
                    "json",
                    "--loc",
                    "run",
                    "--check",
                ])
                .unwrap();
                assert!(matches!(legacy.log_format, LogFormat::Json));
                let Cmd::Infer { cmd: None, args } = legacy.cmd else {
                    panic!("expected legacy inference");
                };
                assert_eq!(args.run.loc, Some(PathBuf::from("run")));
                assert!(args.run.check);

                let explicit = Cli::try_parse_from([
                    "sparkles",
                    "--no-validate",
                    "infer",
                    "run",
                    "--loc",
                    "run",
                    "--full",
                    "--check",
                    "--checks",
                    "disjoint-classes,same-different",
                    "--closure",
                    "none",
                    "--log-format",
                    "json",
                ])
                .unwrap();
                assert!(explicit.no_validate);
                assert!(matches!(explicit.log_format, LogFormat::Json));
                let Cmd::Infer {
                    cmd: Some(InferCmd::Run(run)),
                    ..
                } = explicit.cmd
                else {
                    panic!("expected explicit materialization");
                };
                assert_eq!(run.loc, Some(PathBuf::from("run")));
                assert!(run.full && run.check);
                assert_eq!(run.checks, ["disjoint-classes", "same-different"]);
                assert_eq!(run.closure, "none");

                for (args, expected) in [
                    (&["infer"][..], ErrorKind::MissingRequiredArgument),
                    (&["infer", "run"][..], ErrorKind::MissingRequiredArgument),
                    (
                        &["infer", "run", "--loc", "db", "--justify"][..],
                        ErrorKind::MissingRequiredArgument,
                    ),
                    (
                        &["infer", "run", "--loc", "db", "--status"][..],
                        ErrorKind::UnknownArgument,
                    ),
                    (
                        &["infer", "--loc", "db", "--clear", "--check"][..],
                        ErrorKind::ArgumentConflict,
                    ),
                    (
                        &["infer", "--loc", "db", "--clear", "--full"][..],
                        ErrorKind::ArgumentConflict,
                    ),
                ] {
                    match Cli::try_parse_from(
                        std::iter::once("sparkles").chain(args.iter().copied()),
                    ) {
                        Err(error) => assert_eq!(error.kind(), expected, "{args:?}: {error}"),
                        Ok(_) => panic!("unexpectedly accepted {args:?}"),
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

#[cfg(test)]
mod stream_timeout_config_tests {
    use super::*;
    #[test]
    fn stream_timeout_cli_and_env_precedence() {
        const CHILD: &str = "SPARKLES_ITEM7_CONFIG_TEST_CASE";
        if let Ok(case) = std::env::var(CHILD) {
            std::thread::Builder::new()
                .stack_size(crate::THREAD_STACK)
                .spawn(move || {
                    let mut args = vec!["sparkles", "serve"];
                    if case == "cli" {
                        args.extend([
                            "--stream-idle-timeout",
                            "0.5",
                            "--stream-transfer-timeout",
                            "2",
                        ]);
                    }
                    let parsed = Cli::try_parse_from(args);
                    if case == "invalid" {
                        assert!(parsed.is_err());
                        return;
                    }
                    let Cmd::Serve {
                        stream_idle_timeout,
                        stream_transfer_timeout,
                        ..
                    } = parsed.unwrap().cmd
                    else {
                        unreachable!()
                    };
                    match case.as_str() {
                        "default" => {
                            assert_eq!(stream_idle_timeout, Duration::from_secs(60));
                            assert!(stream_transfer_timeout.is_none());
                        }
                        "env" => {
                            assert_eq!(stream_idle_timeout, Duration::from_secs(3));
                            assert_eq!(stream_transfer_timeout, Some(Duration::from_secs(4)));
                        }
                        "cli" => {
                            assert_eq!(stream_idle_timeout, Duration::from_millis(500));
                            assert_eq!(stream_transfer_timeout, Some(Duration::from_secs(2)));
                        }
                        _ => unreachable!(),
                    }
                })
                .unwrap()
                .join()
                .unwrap();
            return;
        }
        for case in ["default", "env", "cli", "invalid"] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "stream_timeout_config_tests::stream_timeout_cli_and_env_precedence",
                    "--nocapture",
                ])
                .env(CHILD, case)
                .env_remove("SPARKLES_STREAM_IDLE_TIMEOUT")
                .env_remove("SPARKLES_STREAM_TRANSFER_TIMEOUT");
            if case == "env" {
                command
                    .env("SPARKLES_STREAM_IDLE_TIMEOUT", "3")
                    .env("SPARKLES_STREAM_TRANSFER_TIMEOUT", "4");
            }
            if case == "cli" || case == "invalid" {
                command.env("SPARKLES_STREAM_IDLE_TIMEOUT", "NaN");
            }
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "{case}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }

    #[test]
    fn stream_timeout_values_are_checked() {
        for value in ["0", "-1", "NaN", "inf", "1e999", "1e100", "1e-100", "bad"] {
            assert!(parse_stream_timeout(value).is_err(), "{value}");
        }
        assert_eq!(parse_stream_timeout("60").unwrap(), Duration::from_secs(60));
        assert_eq!(
            parse_stream_timeout("0.25").unwrap(),
            Duration::from_millis(250)
        );
    }
}

#[cfg(test)]
mod server_memory_cli_tests {
    use super::*;
    use clap::Parser;
    use sparkles::store::caches::CacheSizes;

    fn sizes(args: &[&str]) -> CacheSizes {
        let mut v = vec!["sparkles"];
        v.extend_from_slice(args);
        v.push("serve");
        server_memory::cache_sizes(&cache_flags(&Cli::try_parse_from(v).unwrap()))
    }

    #[test]
    fn profiles_set_defaults_and_flags_override_them() {
        // the complete CLI parser needs the stack of the server's workers
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(|| {
                assert_eq!(sizes(&[]), CacheSizes::default());
                assert_eq!(sizes(&["--memory-profile", "small"]), CacheSizes::small());
                let s = sizes(&["--memory-profile", "small", "--cache-mb", "512"]);
                assert_eq!(s.blocks, 512 << 20);
                assert_eq!(s.results, CacheSizes::small().results);
                assert_eq!(sizes(&["--result-cache-mb", "0"]).results, 0);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn derived_table_cache_flag_preserves_defaults_and_rejects_overflow() {
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(|| {
                for profile in ["default", "small"] {
                    let cli =
                        Cli::try_parse_from(["sparkles", "--memory-profile", profile, "serve"])
                            .unwrap();
                    assert_eq!(
                        server_memory::derived_table_cache_bytes(&cache_flags(&cli)),
                        sparkles_reasoner::tables::DEFAULT_CAPACITY
                    );
                }
                let cli =
                    Cli::try_parse_from(["sparkles", "serve", "--derived-table-cache-mb", "0"])
                        .unwrap();
                assert_eq!(
                    server_memory::derived_table_cache_bytes(&cache_flags(&cli)),
                    0
                );
                let maximum = (u64::MAX >> 20).to_string();
                let cli = Cli::try_parse_from([
                    "sparkles",
                    "serve",
                    "--derived-table-cache-mb",
                    maximum.as_str(),
                ])
                .unwrap();
                assert_eq!(
                    server_memory::derived_table_cache_bytes(&cache_flags(&cli)),
                    (u64::MAX >> 20) << 20
                );
                for bad in [
                    "-1".to_string(),
                    "not-a-size".to_string(),
                    ((u64::MAX >> 20) + 1).to_string(),
                ] {
                    assert!(
                        Cli::try_parse_from([
                            "sparkles",
                            "serve",
                            "--derived-table-cache-mb",
                            bad.as_str()
                        ])
                        .is_err()
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
