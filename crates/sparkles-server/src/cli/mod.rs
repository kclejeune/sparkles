//! CLI definition (`Cli`, `Cmd`), shared CLI helpers, target selection, and subcommand modules.

pub(crate) mod commands;
pub(crate) mod common;
mod discovery;
mod report;
pub(crate) mod target;

#[cfg(feature = "auth")]
use crate::auth;
use crate::cli_docs;
#[cfg(feature = "graphql")]
use crate::graphql;
#[cfg(feature = "mcp")]
use crate::{ask, ingest, mcp};
#[cfg(feature = "fmt")]
use crate::{fmt, lsp};
#[cfg(feature = "memory")]
use crate::{graphrag, memory_cmd};
use crate::{openapi, replication, server_memory, tools};
use clap::{CommandFactory, Parser, Subcommand};
use std::path::PathBuf;

/// The store and engine flags of [`Cli`]. They are global, so that `sparkles --cache-mb
/// 512 serve` and `sparkles serve --cache-mb 512` both work, but only the commands that
/// open a database or run a server read them. [`command`] hides them everywhere else.
const STORE_FLAGS: &[&str] = &[
    "memory_profile",
    "cache_mb",
    "result_cache_mb",
    "derived_table_cache_mb",
    "service_cache_mb",
    "service_cache_ttl",
    "service_cache_disk_mb",
    "service_cache_mgmt",
    "union_default_graph",
    "aggregate_errors",
    "history_cache_mb",
    "vector_memory_mb",
    "algo_threads",
    "algo_max_threads_per_call",
    "algo_cache_mb",
    "algo_exact_betweenness_max",
    "history_max_generations",
    "no_change_log",
    "change_log_mb",
    "max_snapshots",
    "max_branches",
    "max_branch_depth",
    "max_prefixes",
    "no_patterns",
    "pattern_memory_mb",
    "vocab_codec",
    "no_validate",
    "commit_digests",
    "wal_prealloc_kb",
    "no_group_commit",
    "geo_crs",
];

/// The help heading of [`STORE_FLAGS`] on the commands that read them.
const STORE_HEADING: &str = "Store and engine options";

/// Command paths that open no database of their own and so ignore [`STORE_FLAGS`] and
/// `--branch`, with every command below them. `log` takes `--branch`. The file tools
/// that [`tools::ToolCmd`] flattens into the top level are listed by their own names,
/// except `qparse`, whose physical plan reads the store options.
const NO_STORE_COMMANDS: &[&[&str]] = &[
    &["auth"],
    &["backup", "repo"],
    &["check"],
    &["compare"],
    &["completions"],
    &["config"],
    &["convert"],
    &["csv"],
    &["fmt"],
    &["iri"],
    &["langtag"],
    &["lint"],
    &["log"],
    &["lsp"],
    &["man"],
    &["migrate"],
    &["models"],
    &["notify"],
    &["openapi"],
    &["ping"],
    &["rdfpatch"],
    &["replication"],
    &["repo"],
    &["rset"],
    &["rsparql"],
    &["rupdate"],
    &["secrets"],
    &["source"],
    &["text-dict"],
    &["uparse"],
    &["version"],
];

/// The command line definition as `sparkles` parses it and prints its help: [`Cli`]
/// built, with the store and engine flags hidden from the root and from the commands
/// that ignore them, and grouped under their own heading on the others. A hidden flag
/// still parses, so no command line that passes one stops working.
pub(crate) fn command() -> clap::Command {
    scoped(Cli::command())
}

/// [`command`] without the `help` subcommand, for the man pages, which have no page for
/// it.
pub(crate) fn man_command() -> clap::Command {
    scoped(Cli::command().disable_help_subcommand(true))
}

fn scoped(mut cmd: clap::Command) -> clap::Command {
    // Global arguments reach the subcommands as the command is built, so the copies are
    // changed afterwards. Building also runs the root's deferred help layout. The
    // changes map in place (`mut_args`, `mut_subcommands`), which keeps the lookup
    // tables that building made valid.
    cmd.build();
    cmd.mut_args(|a| {
        if STORE_FLAGS.contains(&a.get_id().as_str()) {
            a.hide(true)
        } else {
            a
        }
    })
    .mut_subcommands(|c| {
        let name = c.get_name().to_string();
        // A server refuses private destinations already, so `--outbound-block-private`
        // changes nothing on `serve` and `mcp`. It still parses there.
        let c = if matches!(name.as_str(), "serve" | "mcp") {
            c.mut_args(|a| {
                if a.get_id() == "outbound_block_private" {
                    a.hide(true)
                } else {
                    a
                }
            })
        } else {
            c
        };
        scope_global_args(c, &[])
    })
}

/// Hide the store flags of `cmd`, whose parent commands are `parents`, and of the
/// commands below it when [`NO_STORE_COMMANDS`] lists its path, and give them their
/// heading otherwise.
fn scope_global_args(cmd: clap::Command, parents: &[String]) -> clap::Command {
    let mut path = parents.to_vec();
    path.push(cmd.get_name().to_string());
    let ignores = NO_STORE_COMMANDS
        .iter()
        .any(|p| p.len() <= path.len() && p.iter().zip(&path).all(|(a, b)| a == b));
    let branch = path[0] != "log";
    let names = path.iter().map(String::as_str).collect::<Vec<_>>();
    let cmd = if let Some(rule) = discovery::prompt(&names) {
        cmd.after_help(rule.help())
    } else {
        cmd
    };
    cmd.mut_args(|a| {
        if !a.is_global_set() {
            return a;
        }
        let id = a.get_id().as_str();
        if ignores && (STORE_FLAGS.contains(&id) || (branch && id == "branch")) {
            a.hide(true)
        } else if STORE_FLAGS.contains(&id) {
            a.help_heading(STORE_HEADING)
        } else {
            a
        }
    })
    .mut_subcommands(|c| scope_global_args(c, &path))
}

/// The installed CLI accepts the same SPARQL media types as query. The
/// memory handler takes the four corresponding short names.
#[cfg(feature = "memory")]
fn memory_options(cmd: clap::Command) -> clap::Command {
    use sparkles::sparql::results::SolutionsFormat;
    fn format(name: &str) -> Result<String, String> {
        Ok(match SolutionsFormat::from_name(name) {
            Some(SolutionsFormat::Json) => "json",
            Some(SolutionsFormat::Csv) => "csv",
            Some(SolutionsFormat::Tsv) => "tsv",
            Some(SolutionsFormat::Xml) => "xml",
            _ => return Err("expected json, csv, tsv, xml or a SPARQL results media type".into()),
        }
        .into())
    }
    cmd.mut_subcommand("query", |query| {
        query.mut_arg("results", |arg| {
            arg.value_parser(format)
                .help("Results of --sparql: json, csv, tsv, xml or the corresponding media type")
        })
    })
}

#[derive(Parser)]
#[command(
    name = "sparkles",
    version,
    defer(cli_docs::group_root_help),
    about = "High-performance RDF/SPARQL database (Jena/Fuseki compatible)"
)]
pub(crate) struct Cli {
    // Inspect argument origins before clap consumes the subcommand.
    #[command(flatten)]
    _targets: target::CheckTargets,
    /// Refuse commands that would prompt, open an editor or start interactive login.
    /// See `config commands` for the installed commands and their requirements.
    #[arg(long, global = true)]
    non_interactive: bool,
    #[command(flatten)]
    pub(crate) store: StoreArgs,
    /// Log format on stderr: text, or json (one object per line)
    #[arg(long, global = true, value_enum, default_value_t = common::LogFormat::Text)]
    pub(crate) log_format: common::LogFormat,
    /// GeoSPARQL: projected CRSs to support beyond the built-in ones, as a JSON file
    /// mapping CRS IRIs to proj4 definitions:
    /// {"<IRI>": {"proj4": "+proj=…", "axis": "en" | "ne"}}
    #[arg(long, global = true, env = "SPARKLES_GEO_CRS", value_name = "FILE")]
    pub(crate) geo_crs: Option<PathBuf>,
    /// The branch to work on, for query, update, load, dump, log, diff, snapshot,
    /// compact, stats, clone and backup create (default: main)
    #[arg(long, global = true, value_name = "NAME")]
    pub(crate) branch: Option<String>,
    #[command(subcommand)]
    pub(crate) cmd: Cmd,
}

// Keep clap's builder for the global store flags off the stack while it
// builds the subcommands. The debug build of `serve` alone uses over 1 MiB.
#[derive(clap::Args)]
#[group(skip)]
pub(crate) struct StoreArgs {
    /// Defaults for the cache sizes (and, with `serve`, the query memory limits): `default`
    /// or `small` for constrained hosts. A flag given on the command line overrides it.
    /// The `default` caches shrink, down to the `small` sizes, when they would take more
    /// than a quarter of the memory of the host or container
    #[arg(long, global = true, value_enum, default_value_t = server_memory::Profile::Default)]
    pub(crate) memory_profile: server_memory::Profile,
    /// Block cache size in MiB, for the whole server (default 1024 on a host with 8.3
    /// GiB or more, `small`: 256)
    #[arg(long, global = true)]
    pub(crate) cache_mb: Option<u64>,
    /// Query result cache size in MiB, for the whole server (0 disables it; default 256,
    /// `small`: 64)
    #[arg(long, global = true)]
    pub(crate) result_cache_mb: Option<u64>,
    /// Derived reasoning table cache in MiB, shared by the process (0 disables it;
    /// default 256, `small`: 64)
    #[cfg(feature = "reasoning")]
    #[arg(long, global = true,
        value_parser = clap::value_parser!(u64).range(..=(u64::MAX >> 20)))]
    pub(crate) derived_table_cache_mb: Option<u64>,
    /// Cache of remote SERVICE results (`SERVICE <cache:…>`) for the whole server, in MiB
    /// (0 disables it; default 64, `small`: 16)
    #[arg(long, global = true)]
    pub(crate) service_cache_mb: Option<u64>,
    /// Seconds a cached remote SERVICE result answers after it was stored, unless the
    /// dataset's service-cache.json says otherwise (0: until it is evicted)
    #[arg(long, global = true, value_name = "SECS", default_value_t = sparkles::sparql::svccache::DEFAULT_TTL.as_secs())]
    pub(crate) service_cache_ttl: u64,
    /// The disk a persistent dataset's SERVICE cache may take, in MiB, when its
    /// service-cache.json sets disk without diskMb (0: no disk tier)
    #[arg(long, global = true, value_name = "N", default_value_t = 256,
        value_parser = clap::value_parser!(u64).range(..=(u64::MAX >> 20)))]
    pub(crate) service_cache_disk_mb: u64,
    /// Let callers with admin on a dataset remove their entries of its SERVICE cache
    /// with se:cacheRm (Jena's enableMgmt)
    #[arg(long, global = true)]
    pub(crate) service_cache_mgmt: bool,
    /// Treat the default graph as the union of all named graphs
    #[arg(long, global = true)]
    pub(crate) union_default_graph: bool,
    /// How aggregates treat errors and values that are not strings: jena (MIN and MAX
    /// over an error are unbound, the default), sparkles (MIN and MAX pass over errors)
    /// or spec (the literal SPARQL reading). `serve` uses it for the datasets without a
    /// setting of their own, and `query` and `update` for their one request
    #[arg(long, global = true, value_name = "READING",
        value_parser = ["jena", "sparkles", "spec"])]
    pub(crate) aggregate_errors: Option<String>,
    /// Memory for materialized past states (point-in-time reads), for the whole server,
    /// in MiB (default 512, `small`: 128)
    #[arg(long, global = true)]
    pub(crate) history_cache_mb: Option<u64>,
    /// Memory for packed vectors and HNSW graphs (`spk:vectorSearch`, vector indexes),
    /// per index generation, in MiB (default: a quarter of available memory, up to 4096)
    #[arg(long, global = true)]
    pub(crate) vector_memory_mb: Option<u64>,
    /// Threads that graph algorithms (`SERVICE algo:…`) may use together, shared by all
    /// calls (0: half the cores)
    #[arg(long, global = true, default_value_t = 0)]
    pub(crate) algo_threads: usize,
    /// Threads one graph-algorithm call may take
    #[arg(long, global = true, default_value_t = 4)]
    pub(crate) algo_max_threads_per_call: usize,
    /// Memory for built projections of graph algorithms, shared by all datasets, in MiB (0
    /// disables the cache; default: 1/16 of available memory, up to 256)
    #[arg(long, global = true)]
    pub(crate) algo_cache_mb: Option<u64>,
    /// Most nodes `algo:betweenness` runs on without `algo:samples`
    #[arg(long, global = true, default_value_t = 100_000)]
    pub(crate) algo_exact_betweenness_max: usize,
    /// Old index generations named snapshots may keep per dataset
    #[arg(long, global = true, default_value_t = 8)]
    pub(crate) history_max_generations: usize,
    /// Do not record the change log that history queries read, unless a dataset's
    /// settings turn it on
    #[arg(long, global = true)]
    pub(crate) no_change_log: bool,
    /// The most disk a dataset's change log may use, in MiB (0: unlimited); a dataset's
    /// settings override it
    #[arg(long, global = true, default_value_t = 1024)]
    pub(crate) change_log_mb: u64,
    /// Named snapshots per dataset
    #[arg(long, global = true, default_value_t = 256)]
    pub(crate) max_snapshots: usize,
    /// Branches per dataset, main included
    #[arg(long, global = true, default_value_t = sparkles::branch::DEFAULT_MAX_BRANCHES)]
    pub(crate) max_branches: usize,
    /// The most upstream log segments a new branch links before it is built as its own
    /// index instead
    #[arg(long, global = true, default_value_t = sparkles::branch::DEFAULT_MAX_BRANCH_DEPTH)]
    pub(crate) max_branch_depth: usize,
    /// Prefixes per dataset (0: unlimited); a new one past it is refused, and loaded
    /// data stops adding its prefixes
    #[arg(long, global = true, default_value_t = sparkles::store::DEFAULT_MAX_PREFIXES)]
    pub(crate) max_prefixes: usize,
    /// Default to skipping predicate patterns in new generations, unless dataset settings
    /// enable them
    #[arg(long, global = true)]
    pub(crate) no_patterns: bool,
    /// Memory in MiB for the distinct predicate patterns while a generation is built; a
    /// generation that needs more is built without them (default: 1/8 of available memory,
    /// up to 1024)
    #[arg(long, global = true)]
    pub(crate) pattern_memory_mb: Option<usize>,
    /// Default vocabulary codec for new generations: `front` or `fsst`. Dataset settings
    /// can override it. Standalone rebuilds without a codec setting keep the current codec
    #[arg(long, global = true)]
    pub(crate) vocab_codec: Option<sparkles::builder::VocabCodec>,
    /// Write without write-time validation (load, update, infer)
    #[arg(long, global = true)]
    pub(crate) no_validate: bool,
    /// Record a change digest with every commit of the databases this command opens
    /// (a database keeps the setting once it is on)
    #[arg(long, global = true)]
    pub(crate) commit_digests: bool,
    /// The most a write-ahead log grows ahead of its commits at once, in KiB, as zero
    /// bytes written and synced in advance (0: no preallocation; each commit appends).
    /// A commit that overwrites preallocated bytes syncs its data without a file-system
    /// journal commit, which on ext4 and XFS takes a fraction of the time
    #[arg(long, global = true, hide = true, default_value_t = sparkles::store::DEFAULT_WAL_PREALLOC_BYTES >> 10)]
    pub(crate) wal_prealloc_kb: u64,
    /// Commit each write with its own synchronization instead of letting concurrent
    /// commits share one (group commit, on by default). SPARKLES_GROUP_COMMIT=off does the
    /// same
    #[arg(long, global = true, hide = true)]
    pub(crate) no_group_commit: bool,
}

#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
pub(crate) enum Cmd {
    /// Print the server version, build details and compatible file formats
    Version {
        /// Include the build identity, enabled features, allocator and format versions
        #[arg(long)]
        verbose: bool,
        /// JSON always includes the complete report
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
    },
    /// Run the SPARQL server with the web UI
    Serve(Box<commands::serve::ServeArgs>),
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
    #[command(defer(memory_options))]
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
        cmd: commands::index::IndexCmd,
    },
    /// Build, rebuild or inspect a database's full-text index (`sparkles index text`)
    #[command(hide = true)]
    TextIndex(commands::index::TextIndexArgs),
    /// The dictionaries of the ja-dict, zh-dict and ko-dict full-text analyzers: fetch
    /// a pinned source with a verified hash, install a local one, or list them
    #[cfg(feature = "text-cjk-dict")]
    #[command(hide = true)]
    TextDict(commands::text_dict::TextDictArgs),
    /// Vector indexes for spk:vectorSearch: create, drop, rebuild, list, status (locally
    /// with --loc, or with --server; `sparkles index vector`)
    #[command(hide = true)]
    Vector(commands::vector::VectorArgs),
    /// Build, rebuild or inspect a database's spatial index (GeoSPARQL; `sparkles index
    /// geo`)
    #[command(hide = true)]
    GeoIndex(commands::geo_index::IndexArgs),
    /// Bulk load RDF files, and CSV and TSV tables, into a database (creates it if
    /// needed)
    Load(commands::load::LoadArgs),
    /// Run a SPARQL query against a database or files
    Query(commands::query::QueryArgs),
    /// Run a SPARQL update against a database
    Update(commands::update::Args),
    /// Apply RDF Patch files to a database, one commit per file, or send them to a
    /// server's patch endpoint
    Patch(commands::patch::PatchArgs),
    /// Write the database, or a dataset on a server, in any RDF syntax (N-Quads by
    /// default), to stdout or a file
    Dump(commands::dump::DumpArgs),
    /// Write-time validation of a database (SHACL, or ShEx with --lang shex): status,
    /// set, or turn off
    #[cfg(any(feature = "shacl", feature = "shex"))]
    Validation(commands::validation::ValidationArgs),
    /// The storage quota of a persistent dataset: print it, set it (--max-mb), or go
    /// back to the default (--default)
    Quota(commands::quota::QuotaArgs),
    /// Layered dataset settings: read and change them on a server, apply or check a
    /// settings file of serve --settings
    Settings(commands::settings::SettingsArgs),
    /// Runtime values of model secrets on a running server: list them, store one from
    /// standard input or a prompt that does not echo, or remove one
    Secrets(commands::secrets::SecretsArgs),
    /// Outbound notifications on a running server: their delivery status, and a test
    /// send to one channel
    Notify(commands::notify::NotifyArgs),
    /// The model store of local models: pull pinned snapshots from the Hugging Face
    /// Hub with verified hashes, list and verify them, or remove one
    Models(commands::models::ModelsArgs),
    /// Manage datasets in a stopped server's catalog or on a running server
    Dataset {
        #[command(subcommand)]
        cmd: commands::dataset::DatasetCmd,
    },
    /// Browse, register and load checksum-pinned catalog sources on a running server
    #[cfg(feature = "auth")]
    Source(commands::resources::SourceArgs),
    /// Show or change a dataset's automatic compaction settings, on a local database or
    /// on a server
    Compaction(commands::compaction::CompactionArgs),
    /// Manage incremental views, on a local database or on a server
    Views(commands::views::ViewsArgs),
    /// Ask a server whether it is ready (GET /$/ready), over HTTPS or HTTP: exit status 0
    /// when it answers 200. The container image's health check runs it.
    #[cfg(feature = "auth")]
    Ping(commands::ping::PingArgs),
    /// Show or change how DESCRIBE describes a resource in a dataset (cbd, scbd or
    /// outgoing, labels, reifiers and limits), on a local database or on a server
    DescribeSettings(commands::describe::DescribeArgs),
    /// Named snapshots (pins that keep a commit readable) and history retention
    Snapshot {
        #[command(subcommand)]
        cmd: commands::snapshot::SnapshotCmd,
    },
    /// Graph algorithms on a database: run PageRank, communities, similarity and
    /// embeddings, write the results back, and manage named projections
    Algo {
        #[command(subcommand)]
        cmd: commands::algo::AlgoCmd,
    },
    /// The OWL 2 ontology of a database's graphs: its summary, its axioms, its profile
    /// checks and edits, and the check of an ontology file
    #[cfg(feature = "ontology")]
    Ontology {
        #[command(subcommand)]
        cmd: commands::ontology::OntologyCmd,
    },
    /// Stored, parameterized queries of a database: list, get, put, delete and run them
    Queries(commands::queries::QueriesArgs),
    /// GraphQL over a database: run a document, and print, install, delete or draft
    /// the mapping schema
    #[cfg(feature = "graphql")]
    Graphql(graphql::GraphqlArgs),
    /// Merge updates into a freshly built index generation
    Compact(commands::compact::CompactArgs),
    /// Add the numeric column (vocab.num) to a database whose current index was built
    /// without it. With the column, a FILTER or ORDER BY on numeric literals that are
    /// not in canonical form reads their values without decoding their keys. A load or
    /// compaction writes it, together with the sparse vocabulary index (vocab.idx) that
    /// every generation has.
    VocabIndex(commands::vocab_index::VocabIndexArgs),
    /// Manage backups. Without a subcommand, write a compressed
    /// N-Quads dump of --loc to --out (zstd unless --compress says otherwise)
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Backup(commands::backup::BackupArgs),
    /// Backup repositories: add, list, show, test, verify, remove, gc, locks
    #[cfg(feature = "backup")]
    Repo {
        #[command(subcommand)]
        cmd: commands::backup::RepoCmd,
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
    Clone(commands::clone::CloneArgs),
    /// Write a portable archive of a dataset at a single commit.
    Export(commands::clone::ExportArgs),
    /// The branches of a database: list, create, show, delete, protect
    Branch {
        #[command(subcommand)]
        cmd: commands::branch::BranchCmd,
    },
    /// Canonical git serialization and branch export
    Git {
        #[command(subcommand)]
        cmd: commands::git::GitCmd,
    },
    /// Merge a branch into another (main by default); exits 2 when conflicts stopped it
    Merge(commands::branch::MergeArgs),
    /// Undo a commit on the --branch branch (main by default) with a new commit; exits 2
    /// when conflicts stopped it
    Revert(commands::branch::RevertArgs),
    /// Apply a commit of another branch to the --branch branch (main by default) with a
    /// new commit; exits 2 when conflicts stopped it
    CherryPick(commands::branch::CherryPickArgs),
    /// Print database statistics
    Stats(commands::stats::StatsArgs),
    /// Verify a database without modifying it (safe next to a running server); exits
    /// 0 when clean, 1 on errors, 2 on warnings only
    Check(commands::check::CheckArgs),
    /// Upgrade a stopped server's databases (--data) or one database (--loc) to the
    /// file versions this release writes; --check lists their versions and the steps
    /// without changing anything. Exits 1 when a database is outside the window
    Migrate(commands::migrate::MigrateArgs),
    /// The quads added and removed between two commits (N, commit:N, time:<RFC 3339>,
    /// snapshot:NAME, head)
    Diff(commands::diff::DiffArgs),
    /// The recorded changes of a range of commits, from the change log: the quads added
    /// and removed, and the commit, time and author of each change
    History(commands::history::HistoryArgs),
    /// List the database's commits (works while a server holds the database)
    Log(commands::log::LogArgs),
    /// Materialize rules, classify OWL ontologies, query with reasoning or explain inferences
    #[cfg(feature = "reasoning")]
    Reason {
        #[command(subcommand)]
        cmd: commands::reason::ReasonCmd,
    },
    /// Materialize inferences (rdfs, rdfs-simple, owl-rl or a Jena rules file), show
    /// their status, or check the data for OWL 2 RL inconsistencies
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Infer(commands::infer::InferCommandArgs),
    /// Print the schema of a database (or data files): classes and predicates with exact
    /// counts and their RDFS/OWL declarations; exits with status 2 when a budget is exceeded
    Schema(commands::schema::SchemaArgs),
    /// Validate data against SHACL shapes or convert shapes files between syntaxes
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Shacl(commands::shacl::ShaclCommandArgs),
    /// ShEx: validate a database (or data files) against a schema and a shape map
    /// (exits with status 1 when an association does not conform), or print schemas
    Shex(commands::shex::ShexArgs),
    // convert (riot), qparse, uparse, compare (rdfdiff), iri, langtag, rsparql, rupdate,
    // rset
    #[command(flatten)]
    Tools(tools::ToolCmd),
    /// Configurations of other servers: import one as serve flags, dataset settings and
    /// an auth configuration, or check what converts
    ///
    /// Sources: fuseki (Apache Jena Fuseki's config.ttl, the service files of
    /// run/configuration/, and shiro.ini or the password file of fuseki:passwd).
    Config(commands::config::ConfigArgs),
    /// CSV and TSV tables: convert them to RDF without loading, or print the CSVW
    /// metadata of the default mapping
    Csv(commands::csv::CsvCmdArgs),
    /// R2RML, RML and YARRRML mappings: run, check and convert them, draft one from a
    /// SQLite database, and manage the mappings stored with a dataset
    Map(commands::map::MapArgs),
}
