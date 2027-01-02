//! `sparkles serve`: run the Fuseki-compatible HTTP/SPARQL server with web UI and optional
//! MCP, GraphQL, TLS, replication, and OpenTelemetry services.

#[cfg(feature = "bolt")]
mod bolt;
mod listener;
pub(crate) mod plan;
use super::{shex as shex_cmd, vector as vector_cmd};
#[cfg(feature = "backup")]
use crate::backup;
use crate::cli::common::no_limit_if_zero;
#[cfg(feature = "graphql")]
use crate::graphql;
#[cfg(feature = "tls")]
use crate::tls;
#[cfg(any(feature = "shacl", feature = "shex"))]
use crate::write_validation;
use crate::{
    THREAD_STACK, alloc, assistant, auth, compaction, compress, config_watch, cpus, exposure,
    fuseki_config, geo, git_sync, governance, http, jobs, model_store, models, notify, obs, otel,
    outbound, prewarm, ratelimit, rdfs, reasoning, replication, resources, server_memory, settings,
    shutdown, startup, state, transport, ui, warm, watches,
};
#[cfg(feature = "mcp")]
use crate::{graphrag, ingest, mcp};
use anyhow::{Context, Result, bail};
use sparkles::store::StoreOptions;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Whether streamed operators may spill to disk (`serve --spill`), and whether their
/// files are encrypted with keys held only in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum SpillMode {
    On,
    Off,
    Encrypted,
}

/// The headings of the fine-grained limits and tuning flags of `serve`. Their flags
/// come last in [`ServeArgs`], because clap orders headings by their first flag, and
/// `-h` leaves them out (`hide_short_help`) while `--help` lists them.
pub(crate) const ADVANCED_REQUEST_LIMITS: &str = "Advanced: request and response limits";
pub(crate) const ADVANCED_MEMORY_LIMITS: &str = "Advanced: memory, spill, and disk budgets";
pub(crate) const ADVANCED_CONCURRENCY: &str = "Advanced: concurrency and background work";

#[derive(clap::Args)]
#[group(skip)]
pub struct ServeArgs {
    /// Read a version 1 JSONC or YAML configuration. Repeat for disjoint sections or distinct instance names.
    #[arg(
        long,
        visible_alias = "deployment",
        value_name = "PATH",
        env = "SPARKLES_CONFIG",
        help_heading = "Datasets and storage"
    )]
    pub config: Vec<PathBuf>,
    #[arg(skip)]
    config_files: Vec<PathBuf>,
    #[arg(skip)]
    inline: sparkles_runtime::config::Inline,
    #[arg(skip)]
    pub(crate) resolver: Option<sparkles_runtime::config::Resolver>,
    /// Print the validated JSON deployment plan without binding or writing files.
    #[arg(long, help_heading = "Datasets and storage")]
    pub dry_run: bool,
    #[arg(skip)]
    prepared: Option<fuseki_config::Prepared>,
    /// Directory holding the dataset registry, databases and backups
    #[arg(long, default_value = "./data", help_heading = "Datasets and storage")]
    pub data: PathBuf,
    /// Address to listen on; a non-loopback address needs --auth-config or
    /// --allow-open-network
    #[arg(
        long,
        env = "SPARKLES_HOST",
        default_value = "127.0.0.1",
        help_heading = "Network and HTTP"
    )]
    pub host: String,
    #[arg(
        long,
        env = "SPARKLES_PORT",
        default_value_t = 3030,
        help_heading = "Network and HTTP"
    )]
    pub port: u16,
    /// Add an in-memory dataset (not persisted), e.g. --mem ds
    #[arg(long, help_heading = "Datasets and storage")]
    pub mem: Vec<String>,
    /// Start from a Fuseki configuration: a config.ttl, or a Fuseki base directory
    /// with config.ttl, configuration/ and shiro.ini. Its datasets, indexes,
    /// inference, timeouts and access rules are converted at each start, and the
    /// flags given here win; a part with no Sparkles equivalent stops the start
    #[arg(long, value_name = "PATH", help_heading = "Datasets and storage")]
    pub fuseki_config: Option<PathBuf>,
    /// Offer the dashboard definitions of this directory read-only (repeatable).
    /// The directories given here replace those of SPARKLES_DASHBOARD_DIRS, which
    /// replace dashboards.provisioning.dirs of --config
    #[arg(
        long = "dashboard-dir",
        value_name = "DIR",
        help_heading = "Datasets and storage"
    )]
    pub dashboard_dirs: Vec<PathBuf>,
    /// Serve an existing database directory, e.g. --loc ds=/path/to/db
    #[arg(long, help_heading = "Datasets and storage")]
    pub loc: Vec<String>,
    /// The directory of the dictionaries of the ja-dict, zh-dict and ko-dict
    /// full-text analyzers, which `sparkles index dict` installs [default:
    /// DATA/text-dicts]
    #[arg(
        long,
        value_name = "DIR",
        env = "SPARKLES_TEXT_DICTS",
        help_heading = "Search, reasoning, and validation"
    )]
    pub text_dicts: Option<PathBuf>,
    /// Default query timeout in seconds [default: 60]
    #[arg(
        long,
        value_name = "TIMEOUT",
        help_heading = "Queries and request limits"
    )]
    pub timeout: Option<f64>,
    /// Largest `timeout` a query or update may ask for, in seconds (0: unlimited);
    /// never below --timeout or --update-timeout
    #[arg(
        long,
        default_value_t = 1800.0,
        help_heading = "Queries and request limits"
    )]
    pub max_timeout: f64,
    /// Reject updates, uploads and admin changes
    #[arg(long, help_heading = "Authentication and access")]
    pub read_only: bool,
    /// Freeze runtime configuration edits while allowing data operations.
    #[arg(long)]
    pub lock_config: bool,
    #[arg(skip)]
    registry: sparkles_runtime::config::Registry,
    /// Admit dry runs on a read-only server while refusing commits.
    #[arg(long, help_heading = "Authentication and access")]
    pub allow_dry_runs: bool,
    /// Maximum estimated candidate quads for a bulk write preview.
    #[arg(
        long,
        default_value_t = 10_000_000,
        help_heading = "Queries and request limits"
    )]
    pub max_bulk_preview_quads: u64,
    /// Disable federated SERVICE calls
    #[arg(long, help_heading = "Queries and request limits")]
    pub no_service: bool,
    #[command(flatten, next_help_heading = "Queries and request limits")]
    pub outbound: outbound::OutboundArgs,
    #[command(flatten, next_help_heading = "Optional services and models")]
    pub models: models::ModelArgs,
    #[command(flatten, next_help_heading = "Optional services and models")]
    pub model_store: model_store::ModelStoreArgs,
    /// Declared dataset settings, as JSON (spec C19 §5): defaults and per-dataset
    /// values of the assistant, memory and ingest settings, and the fields that cannot
    /// be changed at runtime, including server.locked for the model configuration and
    /// its secrets. Read again on SIGHUP, together with --model-config
    #[arg(long, value_name = "FILE", help_heading = "Datasets and storage")]
    pub settings: Option<PathBuf>,
    /// Seal the runtime secret values of `/api/v1/server/secrets` in the data directory
    /// with file:PATH, ring-file:PATH (JSON format 1, primary first), env:VAR, credential:NAME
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
    pub secrets_key: Option<String>,
    #[cfg(feature = "mcp")]
    #[command(flatten, next_help_heading = "Optional services and models")]
    pub ingest: ingest::IngestServeArgs,
    /// How many days each principal's ask history is kept, for datasets whose
    /// assistant settings do not say (0: no history; spec C18 §6.4)
    #[arg(long, value_name = "DAYS", default_value_t = assistant::DEFAULT_HISTORY_DAYS, help_heading = "Optional services and models")]
    pub ask_history_days: u32,
    /// A secret vector indexes may name as their embedding API key, read from an
    /// environment variable or a file when a request is made: NAME=env:VARIABLE or
    /// NAME=file:PATH (repeatable)
    #[arg(
        long,
        value_name = "NAME=SOURCE",
        help_heading = "Optional services and models"
    )]
    pub embedding_secret: Vec<String>,
    /// Compute no embeddings: no worker sends text to a provider, and searches
    /// cannot pass text (the configurations are kept)
    #[arg(long, help_heading = "Optional services and models")]
    pub no_embedding: bool,
    /// Let `LOAD <file:…>` read the files under this directory (and nothing else);
    /// without it, the server refuses file loads
    #[arg(long, value_name = "DIR", help_heading = "Datasets and storage")]
    pub load_dir: Option<PathBuf>,
    /// Let datasets sync from the Git repositories under this directory (and nothing
    /// else), shared by all datasets
    #[arg(long, value_name = "DIR", help_heading = "Datasets and storage")]
    pub git_sync_root: Option<PathBuf>,
    /// Allow Git sync only for mapped datasets. Repeat for each dataset.
    #[arg(
        long,
        value_name = "DATASET=DIR",
        conflicts_with = "git_sync_root",
        help_heading = "Datasets and storage"
    )]
    pub git_sync_dataset_root: Vec<String>,
    /// Record the index blocks and file pages that each persistent dataset used, at
    /// shutdown and every --prewarm-interval seconds, and after a start is ready read
    /// the ones recorded before in the background (off by default)
    #[arg(long, help_heading = "Datasets and storage")]
    pub prewarm: bool,
    /// Enable full-text search for a dataset: NAME, or NAME=CONFIG.json
    #[arg(long, help_heading = "Search, reasoning, and validation")]
    pub text: Vec<String>,
    /// Enable the spatial index (GeoSPARQL) for a dataset: NAME, or NAME=geo.json
    #[arg(long, help_heading = "Search, reasoning, and validation")]
    pub geo: Vec<String>,
    /// Load NTv2 and NADCON datum shift grids before opening any dataset
    #[arg(
        long,
        value_name = "DIR",
        help_heading = "Search, reasoning, and validation"
    )]
    pub geo_grids: Option<PathBuf>,
    /// Set a dataset's write-time validation at startup from NAME=CONFIG.json (the
    /// body of PUT /api/v1/datasets/{ds}/settings/validation), or with NAME alone validate it with the
    /// configuration it has; the data is validated in full and the result logged
    #[arg(
        long,
        value_name = "NAME[=CONFIG]",
        help_heading = "Search, reasoning, and validation"
    )]
    pub validate: Vec<String>,
    /// Answer a dataset's queries over the RDFS closure of its graphs with respect to
    /// the schema in FILE, as Fuseki's --rdfs does (NAME=FILE, repeatable); the
    /// setting is kept like one made with PUT /api/v1/datasets/{ds}/settings/rdfs
    #[arg(
        long,
        value_name = "NAME=FILE",
        help_heading = "Search, reasoning, and validation"
    )]
    pub rdfs: Vec<String>,
    /// Set a dataset's query-time reasoning profile at startup (NAME=PROFILE,
    /// repeatable; spec F17 §2.2): rdfs, rdfs-simple, owl-rl or a Jena rules file as
    /// rules:FILE. The setting is kept like one made with PUT /api/v1/datasets/{ds}/reasoning/query,
    /// and a setting the dataset already has keeps its other members
    #[arg(
        long,
        value_name = "NAME=PROFILE",
        help_heading = "Search, reasoning, and validation"
    )]
    pub query_reasoning: Vec<String>,
    /// Never rewrite GeoSPARQL topological properties, whatever a dataset's geo.json
    /// says
    #[arg(long, help_heading = "Search, reasoning, and validation")]
    pub no_geo_rewrite: bool,
    /// A MapLibre style JSON for the UI's maps (an http(s) URL whose origin the UI's
    /// Content Security Policy allows; the style's tiles, glyphs and sprites must come
    /// from that origin too); without it the UI draws its bundled basemap
    #[arg(
        long,
        value_name = "URL",
        help_heading = "Search, reasoning, and validation"
    )]
    pub map_style_url: Option<String>,
    /// Serve the JSON-LD context or frame at IRI from FILE (repeatable). A request for a
    /// compacted, flattened or framed response can then name it, and so can another
    /// registered context. The server fetches no JSON-LD document.
    #[arg(
        long,
        value_name = "IRI=FILE",
        help_heading = "Search, reasoning, and validation"
    )]
    pub jsonld_context: Vec<String>,
    // the ceilings of GraphQL requests
    #[cfg(feature = "graphql")]
    #[command(flatten, next_help_heading = "Optional services and models")]
    pub graphql: graphql::GraphqlServeArgs,
    /// Greatest upper bound of a variable-length Cypher pattern such as `*1..5`. A
    /// dataset's maxPathLength setting can only lower it
    #[cfg(feature = "cypher")]
    #[arg(
        long,
        value_name = "N",
        default_value_t = 10,
        value_parser = clap::value_parser!(u32).range(1..=256),
        help_heading = "Optional services and models"
    )]
    pub cypher_max_path_length: u32,
    #[cfg(feature = "bolt")]
    #[command(flatten, next_help_heading = "Network and HTTP")]
    pub bolt: bolt::BoltArgs,
    // what the imports of a ShEx schema may read
    #[command(flatten, next_help_heading = "Search, reasoning, and validation")]
    pub shex_imports: shex_cmd::ImportArgs,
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
    pub gsp_direct_naming: Vec<String>,
    /// Do not log one line per request (target `sparkles::access`)
    #[arg(long, help_heading = "Logging, metrics, and tracing")]
    pub no_access_log: bool,
    /// Disable /api/v1/server/metrics and stop recording request metrics
    #[arg(long, help_heading = "Logging, metrics, and tracing")]
    pub no_metrics: bool,
    /// Datasets with their own metric labels; the others share `$other`
    #[arg(long, default_value_t = obs::DEFAULT_METRICS_MAX_DATASETS, help_heading = "Logging, metrics, and tracing")]
    pub metrics_max_datasets: usize,
    /// Also expose Fuseki's metric names (fuseki_requests, fuseki_requests_good,
    /// fuseki_requests_bad, ...) on /api/v1/server/metrics, for dashboards built for Fuseki
    #[arg(
        long,
        conflicts_with = "no_metrics",
        help_heading = "Logging, metrics, and tracing"
    )]
    pub metrics_fuseki_names: bool,
    /// Also serve /$/metrics on this address (HOST:PORT), under the same
    /// authentication; a non-loopback address without --auth-config needs
    /// --allow-open-network
    #[arg(
        long,
        value_name = "HOST:PORT",
        conflicts_with = "no_metrics",
        help_heading = "Logging, metrics, and tracing"
    )]
    pub metrics_addr: Option<String>,
    /// Budget for the estimated memory of a query's intermediate results, in MiB
    /// (0: unlimited; default 8192, `small`: 1024)
    #[arg(long, help_heading = "Memory and spill")]
    pub query_memory_mb: Option<u64>,
    /// Maximum memory in MiB for each durable classification, defaulting to the query limit.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=17592186044415), help_heading = "Memory and spill")]
    pub classify_memory_mb: Option<u64>,
    /// Maximum number of triples in an ontology terminology read.
    #[arg(long, default_value_t = 5_000_000, help_heading = "Memory and spill")]
    pub max_ontology_triples: usize,
    /// Estimated memory that all queries and updates may hold together, in MiB: the
    /// query memory pool. A request waits for a share of it before it runs, and a
    /// query whose state outgrows what is left fails with `503`. The default is half
    /// the memory left after caches, based on physical RAM and cgroup headroom at
    /// startup. The `small` profile caps this at 2048 MiB. An automatic size of zero
    /// keeps admission checks active. An explicit 0 turns the pool off.
    #[arg(long, help_heading = "Memory and spill")]
    pub total_query_memory_mb: Option<u64>,
    /// Whether streamed sorts, groupings, DISTINCT and joins that outgrow their memory
    /// budget write their excess to disk (`on`, the default), do so with every spill
    /// file encrypted under a key held only in memory (`encrypted`), or fail with
    /// their memory budget (`off`). When spill is on by default and its directory
    /// cannot be used, the server warns and runs without spill. `--spill on` and
    /// `--spill encrypted` fail the start instead.
    #[arg(long, value_enum, help_heading = "Memory and spill")]
    pub spill: Option<SpillMode>,
    /// Directory of the spill files, on a local disk, owned by the server's user and
    /// writable by no other user; a tmpfs or ramfs is refused (default:
    /// `<data>/.spill`)
    #[arg(long, value_name = "DIR", help_heading = "Memory and spill")]
    pub spill_dir: Option<PathBuf>,
    /// Honor `validate=false` on writes, which skips write-time validation
    #[arg(long, help_heading = "Authentication and access")]
    pub allow_unvalidated_writes: bool,
    /// Timeout of SPARQL updates without a `timeout` parameter, in seconds (0: none)
    /// [default: 0]
    #[arg(
        long,
        value_name = "UPDATE_TIMEOUT",
        help_heading = "Queries and request limits"
    )]
    pub update_timeout: Option<f64>,
    /// Re-materialize stale inferences automatically once a dataset has had no
    /// commit for this many seconds (off by default; each run holds the writer lock)
    #[arg(
        long,
        value_name = "SECS",
        help_heading = "Search, reasoning, and validation"
    )]
    pub auto_reason: Option<f64>,
    /// Compress responses for clients that accept it: auto or off
    #[arg(
        long,
        default_value = "auto",
        value_name = "MODE",
        help_heading = "Network and HTTP"
    )]
    pub http_compression: String,
    #[command(flatten, next_help_heading = "Network and HTTP")]
    pub transport: transport::TransportArgs,
    /// On SIGTERM or SIGINT, seconds to let requests in flight finish before they
    /// are cancelled (a cancelled write commits nothing)
    #[arg(
        long,
        default_value_t = 20.0,
        value_name = "SECS",
        help_heading = "Queries and request limits"
    )]
    pub shutdown_grace: f64,
    /// Report ready while a dataset that failed to open stays closed; the server is
    /// still `degraded` in GET /api/v1/server/ready
    #[arg(long, help_heading = "Datasets and storage")]
    pub ready_ignore_failed: bool,
    /// What the licence gate of the resource catalog does with data that may not be
    /// redistributed: `warn` reports it, `enforce` refuses it
    #[arg(long, value_enum, default_value_t = resources::license::Policy::Warn, help_heading = "Datasets and storage")]
    pub license_policy: resources::license::Policy,
    #[command(flatten, next_help_heading = "Datasets and storage")]
    pub source_store: resources::load::SourceConfig,
    /// Stop the server when a dataset fails to open, instead of serving the others
    /// degraded
    #[arg(long, help_heading = "Datasets and storage")]
    pub require_all_datasets: bool,
    #[command(flatten, next_help_heading = "Datasets and storage")]
    pub auto_compact: compaction::AutoCompactArgs,
    /// Limit a request class per client: CLASS[@DATASET]=RATE[,burst=N]
    /// [,concurrency=N][,client-concurrency=N][,failure-cost=N] or CLASS=off; classes
    /// auth, query, update, admin (e.g. query=100/s,burst=200)
    #[arg(long, value_name = "SPEC", help_heading = "Queries and request limits")]
    pub rate_limit: Vec<String>,
    /// JSON file of rate limits (re-read on SIGHUP); --rate-limit flags apply on top
    #[arg(long, value_name = "FILE", help_heading = "Queries and request limits")]
    pub rate_limit_config: Option<PathBuf>,
    /// Proxy (address, CIDR, or `unix` for the Unix socket) whose forwarding header
    /// names the client for rate limiting and the auth layer's limits
    #[arg(long, value_name = "CIDR", help_heading = "Queries and request limits")]
    pub rate_limit_trusted_proxy: Vec<String>,
    /// The header trusted proxies name the client in: x-forwarded-for (the default)
    /// or forwarded; the other one is ignored
    #[arg(
        long,
        value_name = "HEADER",
        help_heading = "Queries and request limits"
    )]
    pub rate_limit_trusted_proxy_header: Option<String>,
    /// Export traces and metrics over OTLP (also enabled by OTEL_EXPORTER_OTLP_ENDPOINT
    /// and the other OTEL_* variables)
    #[arg(long, help_heading = "Logging, metrics, and tracing")]
    pub otel: bool,
    /// Record query and update text (db.query.text) and plan operator descriptions in
    /// spans; they may hold data
    #[arg(long, help_heading = "Logging, metrics, and tracing")]
    pub otel_query_text: bool,
    /// One span per executed plan operator, synthesized from the recorded timings
    #[arg(long, help_heading = "Logging, metrics, and tracing")]
    pub otel_plan_spans: bool,
    /// Export log events over OTLP too (also OTEL_LOGS_EXPORTER=otlp)
    #[arg(long, help_heading = "Logging, metrics, and tracing")]
    pub otel_logs: bool,
    /// Enable authentication and per-dataset authorization from this TOML file
    /// (re-read on SIGHUP); without it the server is open
    #[arg(long, value_name = "FILE", help_heading = "Authentication and access")]
    pub auth_config: Option<PathBuf>,
    /// Backup repositories and policies from this TOML file (read-only through the
    /// API; re-read on SIGHUP)
    #[cfg(feature = "backup")]
    #[arg(
        long,
        value_name = "FILE",
        env = "SPARKLES_BACKUP_CONFIG",
        help_heading = "Datasets and storage"
    )]
    pub backup_config: Option<PathBuf>,
    /// Keep the cold ranges of `partitioned` datasets in the S3 bucket that this TOML
    /// file names, behind a local cache (read at startup only)
    #[cfg(feature = "backup")]
    #[arg(
        long,
        value_name = "FILE",
        env = "SPARKLES_SEGMENT_TIER_CONFIG",
        help_heading = "Datasets and storage"
    )]
    pub segment_tier_config: Option<PathBuf>,
    #[command(flatten, next_help_heading = "Authentication and access")]
    pub tls: listener::ListenerArgs,
    /// Static peer allowlist (TOML/JSON) mapping leaf SPKI SHA-256 to replication peers
    #[arg(long, value_name = "FILE", help_heading = "Replication")]
    pub peer_roster_file: Option<PathBuf>,
    /// Primary server URL for CLI-configured read replicas (used with --replicate)
    #[arg(long, value_name = "URL", help_heading = "Replication")]
    pub replica_of: Option<String>,
    /// Dataset to replicate from --replica-of (`ds` or `local=remote`, repeatable)
    #[arg(long, value_name = "DATASET", help_heading = "Replication")]
    pub replicate: Vec<String>,
    /// File containing the bearer token sent by followers (re-read per request)
    #[arg(long, value_name = "FILE", help_heading = "Replication")]
    pub replication_token_file: Option<PathBuf>,
    /// TOML replication configuration file (reloaded on SIGHUP)
    #[arg(long, value_name = "FILE", help_heading = "Replication")]
    pub replication_config: Option<PathBuf>,
    /// Default maximum seconds to wait for `minCommit` / `Sparkles-Min-Commit` (default 10, max 60)
    #[arg(long, value_name = "SECS", help_heading = "Replication")]
    pub min_commit_wait: Option<u64>,
    /// How long a primary retains history generations for a known follower (e.g. `1h`, `30m`, or seconds; default `1h`; `0` disables holds)
    #[arg(
        long,
        value_name = "DUR",
        value_parser = replication::config::parse_duration_or_secs,
        help_heading = "Replication"
    )]
    pub replication_hold_ttl: Option<Duration>,
    /// Idle TTL for an open primary replication capture lease (e.g. `1h`, `30m`, or seconds; default `1h`)
    #[arg(
        long,
        value_name = "DUR",
        value_parser = replication::config::parse_duration_or_secs,
        help_heading = "Replication"
    )]
    pub replication_capture_ttl: Option<Duration>,
    /// Maximum concurrent open replication captures per dataset (default 4)
    #[arg(long, value_name = "N", help_heading = "Replication")]
    pub replication_max_captures: Option<usize>,
    /// Listen on this Unix socket (mode 0660) instead of TCP; with auth, trusted
    /// proxy headers can then be limited to the socket (`proxy.trusted = ["unix"]`)
    #[arg(long, value_name = "PATH", help_heading = "Network and HTTP")]
    pub unix_socket: Option<PathBuf>,
    /// Reload when a file of --settings, --model-config, --auth-config,
    /// --backup-config, --rate-limit-config, --replication-config, --peer-roster-file
    /// or --secrets-key (file and ring-file) changes, as on SIGHUP. The files are read every 2 s, through
    /// symlinks, so an updated Kubernetes ConfigMap or Secret volume is seen too. On by
    /// default on Unix when one of those files is given; --watch-config=false or
    /// SPARKLES_WATCH_CONFIG=0 turns it off
    #[arg(
        help_heading = "Datasets and storage",
        long,
        env = "SPARKLES_WATCH_CONFIG",
        value_name = "BOOL",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    pub watch_config: Option<bool>,
    /// Serve without --auth-config on a non-loopback --host, which is refused
    /// otherwise: every client that can reach the port may then read, write and
    /// administer every dataset
    #[arg(
        help_heading = "Authentication and access",
        long,
        env = exposure::ALLOW_OPEN_NETWORK_ENV,
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    pub allow_open_network: bool,
    /// A browser origin (scheme://host[:port]) whose pages may call the API
    /// cross-origin, without credentials (repeatable; with --auth-config, added to
    /// `cors.origins`). Without auth, such a page may do everything the server
    /// allows. By default no other origin gets CORS headers
    #[arg(
        long,
        value_name = "ORIGIN",
        help_heading = "Authentication and access"
    )]
    pub cors_origin: Vec<String>,
    /// A host name clients reach the server by without --auth-config, such as a
    /// reverse proxy's (repeatable). An open server answers only IP addresses,
    /// localhost, --host and these names, and refuses any other `Host` with 421,
    /// which stops web pages that rebind their DNS name to it; with auth, the same
    /// holds for requests carrying trusted proxy headers from loopback or the Unix
    /// socket
    #[arg(long, value_name = "NAME", help_heading = "Network and HTTP")]
    pub public_host: Vec<String>,
    /// Who may use POST /api/v1/tools/format: on (every caller the server admits), authenticated
    /// (not the anonymous principal) or off
    #[cfg(feature = "fmt")]
    #[arg(long, value_enum, default_value_t = state::FormatEndpoint::On, value_name = "MODE", help_heading = "Optional services and models")]
    pub format_endpoint: state::FormatEndpoint,
    #[cfg(feature = "mcp")]
    #[command(flatten, next_help_heading = "Optional services and models")]
    pub mcp: mcp::http::ServeArgs,
    /// Maximum number of rows of any intermediate result
    #[arg(
        long,
        default_value_t = 200_000_000,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_rows: usize,
    /// Budget for the rows all the operators of one query produce together (0:
    /// unlimited); `max-rows-produced=` lowers it per request
    #[arg(
        long,
        default_value_t = 0,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_rows_produced: u64,
    /// Largest request body of a SPARQL query (also explain and a /shacl shapes
    /// graph), in MiB (0: unlimited)
    #[arg(
        long,
        default_value_t = 16,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_query_body_mb: u64,
    /// Largest request body of a SPARQL update, in MiB (0: unlimited); bulk data
    /// goes through the Graph Store or upload endpoints
    #[arg(
        long,
        default_value_t = 256,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_update_body_mb: u64,
    /// Largest request body of an admin (/$/…) request or a prefix change, in MiB
    /// (0: unlimited)
    #[arg(
        long,
        default_value_t = 16,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_admin_body_mb: u64,
    /// Largest body of a Graph Store write or upload, in MiB, counted after HTTP
    /// decompression (0: unlimited)
    #[arg(
        long,
        default_value_t = 4096,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_upload_mb: u64,
    /// Largest decompressed request body or RDF source size, including plain RDF, in MiB
    /// (0: unlimited)
    #[arg(
        long,
        default_value_t = 65536,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_decompressed_mb: u64,
    /// Budget for the serialized body of a SPARQL query response, in MiB (0: unlimited)
    #[arg(
        long,
        default_value_t = 1024,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_result_mb: u64,
    /// Budget for the serialized body of a Graph Store GET (a graph or whole-dataset
    /// export), in MiB (0: unlimited)
    #[arg(
        long,
        default_value_t = 0,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_export_mb: u64,
    /// Maximum time ready response data or EOF can remain unread, in seconds
    #[arg(
        long,
        env = "SPARKLES_STREAM_IDLE_TIMEOUT",
        default_value = "60",
        value_name = "SECONDS",
        value_parser = parse_stream_timeout,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub stream_idle_timeout: Duration,
    /// Optional absolute streamed-response transfer deadline, in seconds
    #[arg(
        long,
        env = "SPARKLES_STREAM_TRANSFER_TIMEOUT",
        value_name = "SECONDS",
        value_parser = parse_stream_timeout,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub stream_transfer_timeout: Option<Duration>,
    /// The most live queries (`GET /api/v1/datasets/{ds}/live`) running at once across all datasets
    #[arg(
        long,
        value_name = "N",
        default_value_t = 1000,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_live_queries: usize,
    /// The most live queries one principal runs at once across all datasets
    #[arg(
        long,
        value_name = "N",
        default_value_t = 20,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub max_live_queries_per_principal: usize,
    /// Shared worker threads for maintaining incremental views (defaults to available CPUs)
    #[arg(long, value_name = "N", help_heading = ADVANCED_REQUEST_LIMITS, hide_short_help = true)]
    pub view_threads: Option<std::num::NonZeroUsize>,
    /// A view's maintenance pass that runs longer suspends the view
    #[arg(
        long,
        value_name = "SECS",
        default_value_t = 30.0,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub view_pass_timeout: f64,
    /// The facts one query's query-time reasoning (`reasoning=demand`) may derive,
    /// magic facts aside; a request may ask for fewer with `maxDerived` (0: no limit)
    #[arg(
        long,
        value_name = "N",
        default_value_t = state::DEFAULT_REASON_MAX_DERIVED,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub reason_max_derived: usize,
    /// Largest sum of input vertices of one geometry operation (overlay, buffer,
    /// hull, relate); larger ones are a type error
    #[arg(
        long,
        default_value_t = 2_000_000,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub geo_op_vertices: u64,
    /// Largest number of classes, and of predicates, a schema report may have
    #[arg(
        long,
        default_value_t = sparkles::schema::DEFAULT_MAX_ENTRIES,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub schema_max_entries: usize,
    /// Above this many quads, the schema reports of the MCP tools, `check_query` and
    /// the asking pipeline count classes and predicates from the index statistics
    /// instead of scanning the indexes; `off` always scans. `/{ds}/schema` always
    /// scans
    #[arg(
        long,
        value_name = "QUADS",
        default_value_t = state::StatisticsAbove::default(),
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub schema_statistics_above: state::StatisticsAbove,
    /// Largest request body of POST /api/v1/tools/format, in MiB (0: unlimited)
    #[cfg(feature = "fmt")]
    #[arg(
        long,
        default_value_t = 16,
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub format_max_mb: u64,
    /// Estimated workspace and output per format or lint request, in MiB (0: pool only;
    /// default: 1/8 of available memory, up to 512)
    #[cfg(feature = "fmt")]
    #[arg(long, help_heading = ADVANCED_MEMORY_LIMITS, hide_short_help = true)]
    pub format_memory_mb: Option<u64>,
    /// Seconds a POST /api/v1/tools/format request may take, waiting for a slot included
    #[cfg(feature = "fmt")]
    #[arg(
        long,
        default_value_t = 10.0,
        value_name = "SECS",
        help_heading = ADVANCED_REQUEST_LIMITS,
        hide_short_help = true
    )]
    pub format_timeout: f64,
    /// Seconds a request waits for the query memory pool before it answers `503`
    /// with `Retry-After`
    #[arg(
        long,
        default_value_t = 2.0,
        help_heading = ADVANCED_MEMORY_LIMITS,
        hide_short_help = true
    )]
    pub query_admission_wait: f64,
    /// Disk all queries' spill files may reserve together, in MiB, at least 1 (default:
    /// a quarter of the free space of the spill directory at start, at most 64 GiB)
    #[arg(long, help_heading = ADVANCED_MEMORY_LIMITS, hide_short_help = true)]
    pub spill_max_mb: Option<u64>,
    /// Disk one query's spill files may reserve, in MiB; a request may lower it with
    /// `spill-mb`
    #[arg(
        long,
        default_value_t = 16384,
        help_heading = ADVANCED_MEMORY_LIMITS,
        hide_short_help = true
    )]
    pub query_spill_mb: u64,
    /// The memory all views of a dataset may keep together, in MiB (0: no aggregate
    /// ceiling; default: a quarter of available memory, at least 64 MiB)
    #[arg(long, value_name = "MB", help_heading = ADVANCED_MEMORY_LIMITS, hide_short_help = true)]
    pub views_memory_mb: Option<u64>,
    /// Keep the closure of each dataset's last materialization in memory, up to this
    /// many derived triples, so that the next run updates it incrementally (0: keep
    /// none; a run then reads it back from a persistent dataset)
    #[arg(
        long,
        value_name = "N",
        default_value_t = state::DEFAULT_REASON_CACHE_TRIPLES,
        help_heading = ADVANCED_MEMORY_LIMITS,
        hide_short_help = true
    )]
    pub reason_cache_triples: usize,
    /// Memory for each dataset's spatial index, in MiB; a build that would exceed it
    /// is refused and queries run without the index (default: a quarter of available
    /// memory, up to 4096)
    #[arg(
        long,
        help_heading = ADVANCED_MEMORY_LIMITS,
        hide_short_help = true
    )]
    pub geo_mb: Option<u64>,
    /// Refuse (507) to spool a request body to the temporary directory, and to commit
    /// to a persistent dataset or write an N-Quads backup in the data directory,
    /// once that would leave less than this much free disk space, in MiB (0: no
    /// check)
    #[arg(
        long,
        default_value_t = 1024,
        help_heading = ADVANCED_MEMORY_LIMITS,
        hide_short_help = true
    )]
    pub min_free_disk_mb: u64,
    /// Largest size of an in-memory dataset, in MiB: a commit that would grow one
    /// past it is refused with 507 (0: unlimited; default: half of available memory,
    /// up to 4096)
    #[arg(
        long,
        help_heading = ADVANCED_MEMORY_LIMITS,
        hide_short_help = true
    )]
    pub max_mem_dataset_mb: Option<u64>,
    /// Default storage quota of a persistent dataset, in MiB of its directory on
    /// disk: a write that would take a dataset past it is refused with 507 (0:
    /// unlimited); PUT /api/v1/datasets/{ds}/settings/quota or `sparkles quota` sets one per dataset
    #[arg(long, default_value_t = 0, help_heading = ADVANCED_MEMORY_LIMITS, hide_short_help = true)]
    pub max_dataset_mb: u64,
    /// Background tasks (compaction, clones, reasoning, full-text builds, N-Quads
    /// backups) that run at once; more wait, queued (0: no limit; default: half the
    /// cores, clamped to 2..=8). Backup repository tasks have their own
    /// --backup-max-tasks
    #[arg(
        long,
        help_heading = ADVANCED_CONCURRENCY,
        hide_short_help = true
    )]
    pub max_tasks: Option<usize>,
    /// Clones that run at once, within --max-tasks; more wait, queued (0: only
    /// --max-tasks limits them; default: half of --max-tasks, at least 1)
    #[arg(
        long,
        help_heading = ADVANCED_CONCURRENCY,
        hide_short_help = true
    )]
    pub max_clones: Option<usize>,
    /// Datasets opened at once at startup (default: the number of cores, at most 4)
    #[arg(
        long,
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(1..),
        help_heading = ADVANCED_CONCURRENCY,
        hide_short_help = true
    )]
    pub open_threads: Option<u32>,
    /// Open eligible registered datasets on first authorized use
    #[arg(long, help_heading = ADVANCED_CONCURRENCY, hide_short_help = true)]
    pub lazy_open: bool,
    /// Unload idle persistent datasets and branches after S seconds
    #[arg(long, value_name = "S", value_parser = clap::value_parser!(u32).range(1..),
          help_heading = ADVANCED_CONCURRENCY, hide_short_help = true)]
    pub idle_unload: Option<u32>,
    /// Backup, restore, verify and GC tasks that run at once; more wait, queued
    /// (default: a quarter of the cores, clamped to 1..=4)
    #[cfg(feature = "backup")]
    #[arg(long, help_heading = ADVANCED_CONCURRENCY, hide_short_help = true)]
    pub backup_max_tasks: Option<usize>,
    /// Threads that materializations evaluate rules on, shared by all runs (default:
    /// half the cores; 0: all of them, on the pool queries also use)
    #[arg(
        long,
        value_name = "N",
        help_heading = ADVANCED_CONCURRENCY,
        hide_short_help = true
    )]
    pub reason_threads: Option<usize>,
    /// The derived triples a materialization may produce before it fails, for every
    /// run of the server; a request may ask for fewer with `maxInferred` (0: no limit)
    #[arg(
        long,
        value_name = "N",
        default_value_t = state::DEFAULT_REASON_MAX_INFERRED,
        help_heading = ADVANCED_CONCURRENCY,
        hide_short_help = true
    )]
    pub reason_max_inferred: usize,
    /// With --auto-reason: run at the latest this many seconds after the inferences
    /// became stale, even while writes continue (default: 12 x the debounce)
    #[arg(
        long,
        value_name = "SECS",
        requires = "auto_reason",
        help_heading = ADVANCED_CONCURRENCY,
        hide_short_help = true
    )]
    pub auto_reason_max_delay: Option<f64>,
    /// Seconds between two recordings of the prewarm lists (with --prewarm)
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 300.0,
        help_heading = ADVANCED_CONCURRENCY,
        hide_short_help = true
    )]
    pub prewarm_interval: f64,
}

impl ServeArgs {
    /// The files that a SIGHUP reads again and `--watch-config` reloads on change. The
    /// segment tier file is not one of them, since the server keeps its backend and its
    /// cache open for as long as it runs.
    fn reloadable_files(&self) -> Result<Vec<PathBuf>> {
        Ok([
            &self.settings,
            &self.models.model_config,
            &self.auth_config,
            &self.rate_limit_config,
            &self.replication_config,
            &self.peer_roster_file,
            #[cfg(feature = "backup")]
            &self.backup_config,
        ]
        .into_iter()
        .flatten()
        .cloned()
        .chain(self.config_files.iter().cloned())
        .chain(self.sealing_file()?)
        .collect())
    }

    fn sealing_file(&self) -> Result<Option<PathBuf>> {
        settings::secrets::Sealing::file_path(self.secrets_key.as_deref().unwrap_or_default())
    }

    pub fn otel_settings(&self) -> otel::Settings {
        otel::Settings {
            enabled: self.otel,
            query_text: self.otel_query_text,
            plan_spans: self.otel_plan_spans,
            logs: self.otel_logs,
            metrics_max_datasets: self.metrics_max_datasets,
        }
    }
}

pub struct ServeContext<'a> {
    pub app: crate::Application,
    pub memory_profile: server_memory::Profile,
    pub cache_sizes: sparkles::store::caches::CacheSizes,
    pub derived_table_cache_bytes: u64,
    pub aggregate_errors_explicit: bool,
    pub opts: StoreOptions,
    pub otel_guard: otel::Guard,
    pub _marker: std::marker::PhantomData<&'a ()>,
}

/// Whether `serve` watches its configuration files: as `--watch-config` (or
/// `SPARKLES_WATCH_CONFIG`) says when given, and otherwise on wherever the watcher runs
/// (Unix) when there is a file to watch.
fn watch_config_enabled(flag: Option<bool>, any_file: bool) -> bool {
    flag.unwrap_or(cfg!(unix) && any_file)
}

pub fn run(args: ServeArgs, ctx: ServeContext<'_>) -> Result<()> {
    let ServeContext {
        app,
        memory_profile: cli_memory_profile,
        cache_sizes: cli_cache_sizes,
        derived_table_cache_bytes: cli_derived_table_cache_bytes,
        aggregate_errors_explicit,
        opts,
        otel_guard,
        ..
    } = ctx;
    let sealing_file = args.sealing_file()?;
    let reloadable = args.reloadable_files()?;
    let ServeArgs {
        inline,
        resolver,
        data,
        host,
        port,
        mem,
        loc,
        prepared,
        timeout,
        max_timeout,
        read_only,
        lock_config,
        registry,
        allow_dry_runs,
        max_bulk_preview_quads,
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
        git_sync_dataset_root,
        prewarm,
        prewarm_interval,
        text,
        geo,
        validate,
        rdfs,
        query_reasoning,
        geo_mb,
        geo_op_vertices,
        no_geo_rewrite,
        map_style_url,
        dashboard_dirs,
        jsonld_context,
        schema_max_entries,
        schema_statistics_above,
        #[cfg(feature = "graphql")]
        graphql,
        #[cfg(feature = "cypher")]
        cypher_max_path_length,
        #[cfg(feature = "bolt")]
            bolt: bolt_args,
        shex_imports,
        gsp_direct_naming,
        no_access_log,
        no_metrics,
        metrics_max_datasets,
        mut metrics_fuseki_names,
        metrics_addr,
        query_memory_mb,
        classify_memory_mb,
        max_ontology_triples,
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
        view_threads,
        views_memory_mb,
        reason_threads,
        reason_max_inferred,
        reason_max_derived,
        http_compression,
        transport,
        stream_idle_timeout,
        stream_transfer_timeout,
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
        source_store,
        require_all_datasets,
        open_threads,
        lazy_open,
        idle_unload,
        auth_config,
        #[cfg(feature = "backup")]
        backup_config,
        #[cfg(feature = "backup")]
        segment_tier_config,
        #[cfg(feature = "backup")]
        backup_max_tasks,
        unix_socket,
        watch_config,
        tls: tls_args,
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
        format_memory_mb,
        #[cfg(feature = "fmt")]
        format_timeout,
        #[cfg(feature = "mcp")]
        mcp,
        text_dicts,
        ..
    } = args;

    #[cfg(feature = "text-cjk-dict")]
    sparkles::text::dict::set_dir(text_dicts.unwrap_or_else(|| data.join("text-dicts")));
    #[cfg(not(feature = "text-cjk-dict"))]
    let _ = text_dicts;
    let fuseki = prepared.map(fuseki_config::Prepared::install).transpose()?;
    let mut config_direct = Vec::new();
    if let Some(f) = &fuseki {
        config_direct = f.gsp_direct_naming.clone();
        metrics_fuseki_names |= f.metrics_fuseki_names && !no_metrics;
        if f.auto_reason && auto_reason.is_none() {
            auto_reason = Some(5.0);
        }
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
    #[cfg(feature = "bolt")]
    bolt_args.check(auth_config.is_some(), allow_open_network)?;
    if tls_args.tls_cert.is_some() && unix_socket.is_some() {
        bail!("--tls-cert applies to the TCP listener, not to --unix-socket");
    }
    // a certificate that does not load stops the server before it binds
    #[cfg_attr(not(feature = "tls"), allow(unused_variables))]
    let listener = tls_args.open()?;
    let bound = if unix_socket.is_some() { "unix" } else { &host };
    let auth = auth::load(
        auth_config.as_deref(),
        &data,
        bound,
        tls_args.tls_cert.is_some(),
    )?;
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
    if !aggregate_errors_explicit && let Some(m) = fuseki.as_ref().and_then(|f| f.aggregate_errors)
    {
        opts.aggregate_errors = m;
    }
    let max_mem_dataset_mb =
        max_mem_dataset_mb.unwrap_or_else(server_memory::default_max_mem_dataset_mb);
    let geo_mb = geo_mb.unwrap_or_else(server_memory::default_geo_mb);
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
    let jsonld_contexts = crate::tools::jsonld::local_documents(&jsonld_context)?;
    #[cfg(feature = "backup")]
    let segment_tier = match &segment_tier_config {
        Some(file) => {
            let config = sparkles::backup::segments::SegmentTierConfig::load(file)?;
            let tier = config
                .open(&data)
                .with_context(|| format!("--segment-tier-config {}", file.display()))?;
            opts.segment_tier = Some(tier.clone());
            Some((tier, config.max_transfers))
        }
        None => None,
    };
    let watch_config = watch_config_enabled(watch_config, !reloadable.is_empty());
    let watched = if watch_config { reloadable } else { Vec::new() };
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
        server_memory::query_memory_mb(query_memory_mb, cli_memory_profile, pool_bytes),
        pool_bytes.map_or("off".to_string(), |b| format!("{} MiB", b >> 20)),
    );
    // the registered persistent datasets open after the listener is bound
    let builder = state::AppStateBuilder::new(&data, opts, Duration::from_secs_f64(timeout))
        .with_memory(pool_bytes);
    #[cfg(feature = "mcp")]
    let builder = sparkles_assist::configure_builder(builder);
    let (mut st, pending) = builder.build_deferred()?;
    st.residency.lazy = lazy_open;
    st.residency.idle = idle_unload.map(|s| Duration::from_secs(s.into()));
    st.ready_ignore_failed = ready_ignore_failed;
    st.license_policy = license_policy;
    st.source_store = source_store;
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
    st.start_instances(inline.published.clone())?;
    let replication_args = replication::config::ReplicationCliArgs {
        replica_of,
        replicate,
        token_file: replication_token_file,
        config_file: replication_config,
        peer_roster_file: peer_roster_file.clone(),
        min_commit_wait_secs: min_commit_wait,
        hold_ttl: replication_hold_ttl,
        capture_ttl: replication_capture_ttl,
        max_captures: replication_max_captures,
    };
    let (rep_cfg, peer_roster) = sparkles_runtime::reload::replication(&replication_args)?;
    let peer_auth_enforced =
        tls_args.tls_client_ca.is_some() || peer_roster_file.is_some() || !rep_cfg.peers.is_empty();
    let rep_mgr = replication::ReplicationManager::new(rep_cfg, peer_roster);
    rep_mgr.set_peer_auth_enforced(peer_auth_enforced);
    let auth_bytes = auth_config.as_deref().and_then(|p| std::fs::read(p).ok());
    rep_mgr.set_auth_policy_digest(auth_bytes.as_deref());
    st.replication = rep_mgr;
    st.cors_origins = cors_origin;
    st.hosts = hosts;
    st.map_style_url = map_style_url;
    st.dashboard_dirs = dashboard_dirs;
    st.jsonld_contexts = Arc::new(jsonld_contexts);
    if let Some(w) = auth::proxy_host_warning(&st, !public_host.is_empty()) {
        tracing::warn!(target: "sparkles", "{w}");
    }
    #[cfg(feature = "backup")]
    {
        let backup_max_tasks = backup_max_tasks.unwrap_or_else(state::default_backup_max_tasks);
        let mut b = backup::BackupState::new(&data, backup_config, backup_max_tasks)?;
        if let Some(f) = &auth_config {
            b.forbid_config_dir(f);
        }
        st.catalog.share_repositories(b.registry.clone())?;
        st.backup = Some(Arc::new(b));
    }
    st.read_only = read_only;
    st.config_registry = registry;
    st.config_registry.lock_config = lock_config;
    st.config_registry.read_only = read_only;
    st.allow_dry_runs = allow_dry_runs;
    st.max_bulk_preview_quads = max_bulk_preview_quads;
    st.allow_service = !no_service;
    st.outbound = outbound.policy()?;
    // the identity provider's and the telemetry exporters' clients follow the same switches
    sparkles::outbound::set_process_switches(st.outbound.switches.clone());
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
        outbound: st.outbound.for_ai(),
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
    } else if !git_sync_dataset_root.is_empty() {
        st.git_sync
            .set_dataset_roots(&git_sync_dataset_root)
            .map_err(|e| anyhow::anyhow!("--git-sync-dataset-root {e}"))?;
    }
    // the model configuration is the `models` settings kind (spec C19 §11): the
    // declared --model-config, the runtime layer of the data directory and the
    // locks of the settings file
    st.settings.server.sealing = settings::secrets::Sealing::start(secrets_key.as_deref(), &data)?;
    settings::server::start_with(&mut st, settings.as_deref(), &models, &inline)?;
    #[cfg(feature = "backup")]
    settings::secrets::record_inventory(&st)?;
    if let (Some(local), Some(m)) = (&st.local_models, st.configured_models()) {
        local.validate_manifests(&m.config)?;
    }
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
    #[cfg(feature = "cypher")]
    {
        st.cypher_max_path_length = cypher_max_path_length;
    }
    st.gsp_direct_naming = state::GspDirectNaming::layered(&config_direct, &gsp_direct_naming)
        .map_err(|e| anyhow::anyhow!(e))?;
    st.allow_unvalidated_writes = allow_unvalidated_writes;
    st.stream_idle_timeout = stream_idle_timeout;
    st.stream_transfer_timeout = stream_transfer_timeout;
    st.http_compression =
        compress::HttpCompression::parse(&http_compression, "default", "zstd,br,gzip,deflate")?;
    st.access_log = !no_access_log;
    st.metrics = obs::Metrics::new(!no_metrics, metrics_max_datasets);
    st.metrics.fuseki_names = metrics_fuseki_names;
    let resolved_max_tasks = max_tasks.unwrap_or_else(state::default_max_tasks);
    let resolved_max_clones = max_clones.unwrap_or_else(|| {
        if resolved_max_tasks == 0 {
            state::default_max_clones()
        } else {
            state::default_max_clones_for(resolved_max_tasks)
        }
    });
    st.task_queue.set_max(resolved_max_tasks);
    st.task_queue.set_kind_max("clone", resolved_max_clones);
    st.compaction = auto_compact.state()?;
    #[cfg(feature = "backup")]
    if let Some((tier, max_transfers)) = segment_tier {
        st.tiering = sparkles_runtime::tiering::Tiering::new(tier, max_transfers);
    }
    let mib = |m: u64| (m > 0).then_some(m << 20);
    st.limits = state::Limits {
        classify_memory_bytes: classify_memory_mb.map(|m| m << 20),
        max_ontology_triples,
        query_memory_bytes: server_memory::query_memory_bytes(
            query_memory_mb,
            cli_memory_profile,
            pool_bytes,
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
        let format_memory_mb =
            format_memory_mb.unwrap_or_else(server_memory::default_format_memory_mb);
        st.format = state::FormatConf {
            endpoint: format_endpoint,
            max_bytes: mib(format_max_mb),
            memory_bytes: mib(format_memory_mb),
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
    let default_views = sparkles::incr::RuntimeOptions::default();
    st.views_options = sparkles::incr::RuntimeOptions {
        pass_pool: view_threads
            .map(sparkles::incr::ViewPool::new)
            .unwrap_or_default(),
        max_live: max_live_queries,
        max_live_per_principal: max_live_queries_per_principal,
        pass_timeout: Duration::from_secs_f64(view_pass_timeout),
        views_memory: match views_memory_mb {
            Some(0) => None,
            Some(m) => Some(m << 20),
            None => default_views.views_memory,
        },
        ..default_views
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
    let mut limit_cfg = limit_sources.load_with(inline.rate_limits.as_ref())?;
    // Keep a slot for a policy first declared on a later root reload.
    if resolver.is_some() && limit_cfg.is_none() {
        limit_cfg = Some(Default::default());
    }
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
    #[cfg(feature = "bolt")]
    if let Some(w) = bolt_args.warning(tls_args.tls_cert.is_some()) {
        tracing::warn!(target: "sparkles", "{w}");
    }
    let st = Arc::new(st);
    providers.attach(&st);
    otel::register_metrics(&st);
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
    let after_open = move |st: &Arc<state::AppState>, stop: &startup::StopFlag| -> Result<()> {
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
    let hybrid = cpus::Hybrid::detect();
    let mut pool = rayon::ThreadPoolBuilder::new()
        .thread_name(|i| format!("query-{i}"))
        .start_handler(|_| cpus::query_thread_started());
    if let Some(h) = &hybrid
        && std::env::var_os("RAYON_NUM_THREADS").is_none()
    {
        let limit = std::thread::available_parallelism().map_or(1, |n| n.get());
        pool = pool.num_threads(h.query_threads().min(limit));
    }
    let _ = pool.build_global();
    rayon::broadcast(|_| ());
    // The first request would otherwise read the code it runs from disk (see `warm`).
    // Skip this below 1 GiB, where the page cache it fills counts against a tight
    // container limit.
    if server_memory::available_memory().is_none_or(|m| m >= 1 << 30) {
        warm::spawn_code_read_ahead();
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
    alloc::start_idle_release(Duration::from_millis(1000));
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
            stop.check()?;
            // the outcome is in the debug log: the server serves either way
            let _ = warm::warm_up(st, &rt);
            Ok(())
        }
    };
    // backup tasks drive the repository engine on this runtime
    #[cfg(feature = "backup")]
    backup::start_managed(&st, rt.handle());
    // GraphRAG refreshes that follow the change feed (C22 §5)
    #[cfg(feature = "mcp")]
    graphrag::refresh::start(&st, rt.handle());
    let grace = Duration::from_secs_f64(shutdown_grace);
    let connection_limits = transport.limits();
    let st_after = st.clone();
    // a startup step that fails after the listener is bound stops the server with
    // its error
    let fatal: Arc<parking_lot::Mutex<Option<anyhow::Error>>> = Default::default();
    let fatal_notify = Arc::new(tokio::sync::Notify::new());
    let fatal_after = fatal.clone();
    let startup_slot: Arc<parking_lot::Mutex<Option<sparkles_runtime::lifecycle::Managed>>> =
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
            // the same limits, counted apart so that a full main listener leaves room for
            // the scrape that reports it
            let limits = connection_limits.clone();
            let stats = Arc::<transport::Stats>::default();
            let l = transport::Plain::new(l, admission(&st, &limits, &stats));
            let app = obs::metrics_router(st.clone());
            tokio::spawn(async move {
                let forever = std::future::pending();
                if let Err(e) = transport::serve(l, app, limits, stats, forever).await {
                    tracing::error!(target: "sparkles", "metrics listener failed: {e}");
                }
            });
        }
        #[cfg(feature = "bolt")]
        let mut bolt = bolt_args.start(&st, listener.as_ref(), grace).await?;
        #[cfg(feature = "bolt")]
        let stop_bolt = bolt.as_mut().and_then(bolt::Running::stopper);
        #[cfg(unix)]
        let unix = match &unix_socket {
            Some(path) => Some(bind_unix(path)?),
            None => None,
        };
        #[cfg(not(unix))]
        if unix_socket.is_some() {
            bail!("--unix-socket needs a Unix platform");
        }
        let scheme = if tls_args.tls_cert.is_some() {
            "https"
        } else {
            "http"
        };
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
        // Keep the advertisement inside the serving future and catalog lease.
        // Discovery is optional, including on systems without private IPC.
        #[cfg(feature = "auth")]
        let _owner = tcp
            .as_ref()
            .and_then(|socket| socket.local_addr().ok())
            .filter(|bound| bound.ip().is_loopback())
            .and_then(|bound| {
                sparkles_runtime::config::session::Advertisement::serve(
                    &st.data_dir,
                    format!("{scheme}://{bound}"),
                )
                .inspect_err(|e| tracing::warn!("Local discovery unavailable: {e}"))
                .ok()
            });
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
        #[cfg(feature = "auth")]
        if let Some(a) = &st.auth {
            auth::maintain(a);
        }
        st.replication.start_workers(st.clone(), false);
        if let Some(rl) = &st.rate_limit {
            ratelimit::spawn_sweeper(rl.clone(), Duration::from_secs(60));
        }
        #[cfg(unix)]
        let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
        // the listener is bound: open the datasets, then finish startup and
        // become ready (spec C01 §4.1)
        let notify = fatal_notify.clone();
        let opening = sparkles_runtime::lifecycle::Managed::start(
            st.clone(),
            pending,
            open_options,
            after_open,
            move |e| {
                tracing::error!(target: "sparkles", "startup failed, stopping: {e:#}");
                *fatal.lock() = Some(e);
                notify.notify_one();
            },
        )?;
        let control = opening.control();
        let paths = config_watch::Paths::new(watched.clone());
        let sources = Arc::new(sparkles_runtime::reload::Sources {
            root: resolver,
            watched: paths.clone(),
            models,
            limits: limit_sources,
            replication: replication_args,
        });
        let reload = control.clone();
        let reload_state = st.clone();
        let watch_reply = Arc::new(parking_lot::Mutex::new(None));
        let watcher = if watch_config && !watched.is_empty() {
            let target = control.clone();
            for path in &watched {
                tracing::info!(target: "sparkles::config_watch", "watching {} for changes", path.display());
            }
            let pending = watch_reply.clone();
            let key = sealing_file.map(|path| {
                (
                    path,
                    st.settings.server.sealing.clone(),
                    st.data_dir.clone(),
                )
            });
            Some(config_watch::spawn_with_key(
                paths,
                Default::default(),
                key,
                move |changed, reply| {
                    *pending.lock() = Some(reply);
                    tracing::info!(target: "sparkles::config_watch", ?changed, "configuration changed");
                    target.reload()
                },
            )?)
        } else {
            None
        };
        #[cfg(unix)]
        {
            let target = control.clone();
            tokio::spawn(async move {
                while hup.recv().await.is_some() {
                    target.reload();
                }
            });
        }
        let observer = watcher.as_ref().map(config_watch::Watcher::observer);
        tokio::spawn(async move {
            loop {
                reload.reload_requested().await;
                let reply = watch_reply.lock().take();
                let result = sources
                    .clone()
                    .reload_watched(reload_state.clone(), observer.clone())
                    .await;
                if let Some(reply) = reply {
                    let _ = reply.send(config_watch::handled(&result));
                }
                match result {
                    Ok(generation) => {
                        tracing::info!(target:"sparkles",generation,"configuration reloaded")
                    }
                    Err(error) => {
                        tracing::error!(target:"sparkles",%error,"configuration not reloaded")
                    }
                }
            }
        });
        if let Err(error) = sparkles_runtime::lifecycle::check_statistics(&st) {
            tracing::debug!(target: "sparkles", %error, "not checking the statistics ahead");
        }
        if prewarm {
            *prewarm_slot.lock() = prewarm::start(st.clone(), prewarm_interval);
        }
        *startup_slot.lock() = Some(opening);
        #[cfg(feature = "mcp")]
        let st2 = st.clone();
        let app = app.router(st.clone());
        let (draining_tx, draining) = tokio::sync::oneshot::channel();
        let shutdown = async move {
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = fatal_notify.notified() => {}
            }
            // before the requests drain: startup opens no more datasets
            control.drain();
            // open MCP streams would hold the shutdown up
            #[cfg(feature = "mcp")]
            if let Some(m) = mcp::http::conf(&st2) {
                m.shutdown.cancel();
            }
            tracing::info!(target: "sparkles", "shutting down: finishing requests in flight (up to {grace:?})");
            let _ = draining_tx.send(());
            #[cfg(feature = "bolt")]
            if let Some(stop) = stop_bolt {
                let _ = stop.send(());
            }
        };
        let limits = connection_limits;
        let stats = st.transport.get_or_init(Default::default).clone();
        let admission = admission(&st, &limits, &stats);
        // over TLS the connection's handshakes run beside the accept loop, and
        // requests say they came over https
        #[cfg(feature = "tls")]
        let (tls, tcp) = match (listener, tcp) {
            (Some((certs, client_auth)), Some(l)) => {
                if let Some(bits) = certs.weak_rsa_bits() {
                    tracing::warn!(target: "sparkles::tls",
                        "the server certificate has an RSA key of {bits} bits; CNSA needs at least 3072");
                }
                tls::spawn_reload(certs.clone(), client_auth.clone());
                (
                    Some(tls::TlsListener::new(
                        l,
                        tls::ServerTls::new(certs, client_auth)?,
                        admission.clone(),
                    )),
                    None,
                )
            }
            (_, l) => (None, l),
        };
        #[cfg(feature = "tls")]
        if let Some(l) = tls {
            let app = match tls_args.hsts_max_age {
                Some(max_age) => sparkles_runtime::scheme::with_hsts(app, max_age),
                None => app,
            };
            let serve = transport::serve(l, app, limits, stats, shutdown);
            let drained = shutdown::drain(serve, draining, grace).await?;
            #[cfg(feature = "bolt")]
            if let Some(b) = bolt {
                b.stopped(grace).await;
            }
            if drained == shutdown::Drained::GraceElapsed {
                tracing::warn!(target: "sparkles",
                    "shutdown grace of {grace:?} elapsed: cancelling the requests still in flight"
                );
            }
            return anyhow::Ok(());
        }
        #[cfg(unix)]
        let drained = match (unix, tcp) {
            (Some(l), _) => {
                let l = transport::Plain::new(l, admission);
                let serve = transport::serve(l, app, limits, stats, shutdown);
                shutdown::drain(serve, draining, grace).await?
            }
            (None, Some(l)) => {
                let l = transport::Plain::new(l, admission);
                let serve = transport::serve(l, app, limits, stats, shutdown);
                shutdown::drain(serve, draining, grace).await?
            }
            (None, None) => shutdown::Drained::Finished,
        };
        #[cfg(not(unix))]
        let drained = match tcp {
            Some(l) => {
                let l = transport::Plain::new(l, admission);
                let serve = transport::serve(l, app, limits, stats, shutdown);
                shutdown::drain(serve, draining, grace).await?
            }
            None => shutdown::Drained::Finished,
        };
        #[cfg(feature = "bolt")]
        if let Some(b) = bolt {
            b.stopped(grace).await;
        }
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
    shutdown_requests(rt, &st_after, shutdown::CANCEL_WAIT);
    // a shutdown while datasets open waits for those opening now, and leaves
    // the rest registered for the next start
    if let Some(s) = startup_after.lock().take()
        && let Err(error) = s.shutdown(Instant::now() + shutdown::CANCEL_WAIT)
    {
        tracing::warn!(target: "sparkles", %error, "worker shutdown timed out, continuing final cleanup");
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

/// Dropping handlers signals cancellation. A write already committing can
/// finish while the request runtime drains.
fn shutdown_requests(rt: tokio::runtime::Runtime, st: &state::AppState, wait: Duration) {
    let deadline = Instant::now() + wait;
    rt.shutdown_timeout(deadline.saturating_duration_since(Instant::now()));
    st.shutdown_writers(deadline.saturating_duration_since(Instant::now()));
}

#[test]
fn stalled_readers_and_writers_share_one_shutdown_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let st = state::AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap();
    let ds = st.attach("ds", state::DbType::Persistent, None).unwrap();
    let writer = st.write_executor(&ds, &Default::default());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (release_reader, reader_stop) = std::sync::mpsc::channel::<()>();
    let (release_writer, writer_stop) = std::sync::mpsc::channel::<()>();
    rt.block_on(async {
        let (started, reader_ready) = tokio::sync::oneshot::channel();
        tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = reader_stop.recv_timeout(Duration::from_secs(10));
        });
        reader_ready.await.unwrap();
        let (started, writer_ready) = tokio::sync::oneshot::channel();
        tokio::spawn(writer.run(move || {
            started.send(()).unwrap();
            let _ = writer_stop.recv_timeout(Duration::from_secs(10));
            Ok(())
        }));
        tokio::time::timeout(Duration::from_secs(5), writer_ready)
            .await
            .expect("writer queued behind blocked reader")
            .unwrap();
    });
    let wait = Duration::from_millis(500);
    let start = Instant::now();
    shutdown_requests(rt, &st, wait);
    let elapsed = start.elapsed();
    drop((release_reader, release_writer));
    assert!(elapsed >= wait && elapsed < wait + wait / 2, "{elapsed:?}");
}

/// The connection caps of a listener. A trusted proxy carries many clients, so the cap per
/// peer leaves it out.
fn admission(
    st: &Arc<state::AppState>,
    limits: &transport::Limits,
    stats: &Arc<transport::Stats>,
) -> transport::Admission {
    let st = st.clone();
    let trusted = move |ip| auth::trusted_proxy(&st, ratelimit::PeerAddr::Ip(ip));
    transport::Admission::new(limits, stats.clone(), Box::new(trusted))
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
            serde_json::from_slice::<settings::index::TextInput>(
                &std::fs::read(path).with_context(|| format!("reading {path}"))?,
            )
            .with_context(|| format!("{path}: invalid full-text configuration"))?
            .into_config()?,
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

/// Reject nonfinite, rounded-to-zero and unrepresentable server timer durations.
fn parse_stream_timeout(text: &str) -> std::result::Result<Duration, String> {
    let seconds: f64 = text
        .parse()
        .map_err(|_| "expected positive seconds".to_owned())?;
    stream_timeout(seconds)
}

fn stream_timeout(seconds: f64) -> std::result::Result<Duration, String> {
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err("expected finite positive seconds".into());
    }
    let duration = Duration::try_from_secs_f64(seconds).map_err(|e| e.to_string())?;
    if duration.is_zero() || Instant::now().checked_add(duration).is_none() {
        return Err("stream timeout is not representable".into());
    }
    Ok(duration)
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
mod stream_timeout_config_tests {
    use super::*;
    use crate::{Cli, Cmd};
    use clap::Parser;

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
                    let Cmd::Serve(serve_args) = parsed.unwrap().cmd else {
                        unreachable!()
                    };
                    let stream_idle_timeout = serve_args.stream_idle_timeout;
                    let stream_transfer_timeout = serve_args.stream_transfer_timeout;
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
                    "cli::commands::serve::stream_timeout_config_tests::stream_timeout_cli_and_env_precedence",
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
mod watch_config_tests {
    use super::watch_config_enabled;
    use crate::{Cli, Cmd};
    use clap::FromArgMatches;

    #[test]
    fn default_follows_the_files() {
        assert_eq!(watch_config_enabled(None, true), cfg!(unix));
        assert!(!watch_config_enabled(None, false));
        assert!(watch_config_enabled(Some(true), false));
        assert!(!watch_config_enabled(Some(false), true));
    }

    fn checked(args: &[&str]) -> Result<Option<bool>, String> {
        let mut argv = vec!["sparkles", "serve"];
        argv.extend_from_slice(args);
        let matches = crate::cli::command()
            .try_get_matches_from(argv)
            .map_err(|e| e.to_string())?;
        match Cli::from_arg_matches(&matches).unwrap().cmd {
            Cmd::Serve(a) => Ok(a.watch_config),
            _ => unreachable!(),
        }
    }

    fn parsed(args: &[&str]) -> Option<bool> {
        checked(args).unwrap()
    }

    #[test]
    fn flag_forms() {
        // SPARKLES_WATCH_CONFIG would change the unflagged parse
        if std::env::var_os("SPARKLES_WATCH_CONFIG").is_some() {
            return;
        }
        assert_eq!(parsed(&[]), None);
        assert_eq!(parsed(&["--watch-config"]), Some(true));
        assert_eq!(parsed(&["--watch-config=false"]), Some(false));
        assert_eq!(parsed(&["--watch-config=1"]), Some(true));
        assert!(checked(&["--no-watch-config"]).is_err());
    }
}

#[cfg(test)]
mod advanced_flag_tests {
    use super::*;
    use crate::{Cli, Cmd};
    use clap::{CommandFactory, Parser};

    /// The fine-grained flags under the advanced headings, as `serve --help` lists them.
    const ADVANCED: &[(&str, &str)] = &[
        ("max-rows", ADVANCED_REQUEST_LIMITS),
        ("max-rows-produced", ADVANCED_REQUEST_LIMITS),
        ("max-query-body-mb", ADVANCED_REQUEST_LIMITS),
        ("max-update-body-mb", ADVANCED_REQUEST_LIMITS),
        ("max-admin-body-mb", ADVANCED_REQUEST_LIMITS),
        ("max-upload-mb", ADVANCED_REQUEST_LIMITS),
        ("max-decompressed-mb", ADVANCED_REQUEST_LIMITS),
        ("max-result-mb", ADVANCED_REQUEST_LIMITS),
        ("max-export-mb", ADVANCED_REQUEST_LIMITS),
        ("stream-idle-timeout", ADVANCED_REQUEST_LIMITS),
        ("stream-transfer-timeout", ADVANCED_REQUEST_LIMITS),
        ("max-live-queries", ADVANCED_REQUEST_LIMITS),
        ("max-live-queries-per-principal", ADVANCED_REQUEST_LIMITS),
        ("view-threads", ADVANCED_REQUEST_LIMITS),
        ("view-pass-timeout", ADVANCED_REQUEST_LIMITS),
        ("reason-max-derived", ADVANCED_REQUEST_LIMITS),
        ("geo-op-vertices", ADVANCED_REQUEST_LIMITS),
        ("schema-max-entries", ADVANCED_REQUEST_LIMITS),
        ("schema-statistics-above", ADVANCED_REQUEST_LIMITS),
        #[cfg(feature = "fmt")]
        ("format-max-mb", ADVANCED_REQUEST_LIMITS),
        #[cfg(feature = "fmt")]
        ("format-timeout", ADVANCED_REQUEST_LIMITS),
        #[cfg(feature = "fmt")]
        ("format-memory-mb", ADVANCED_MEMORY_LIMITS),
        ("query-admission-wait", ADVANCED_MEMORY_LIMITS),
        ("spill-max-mb", ADVANCED_MEMORY_LIMITS),
        ("query-spill-mb", ADVANCED_MEMORY_LIMITS),
        ("views-memory-mb", ADVANCED_MEMORY_LIMITS),
        ("reason-cache-triples", ADVANCED_MEMORY_LIMITS),
        ("geo-mb", ADVANCED_MEMORY_LIMITS),
        ("min-free-disk-mb", ADVANCED_MEMORY_LIMITS),
        ("max-mem-dataset-mb", ADVANCED_MEMORY_LIMITS),
        ("max-dataset-mb", ADVANCED_MEMORY_LIMITS),
        ("max-tasks", ADVANCED_CONCURRENCY),
        ("max-clones", ADVANCED_CONCURRENCY),
        ("open-threads", ADVANCED_CONCURRENCY),
        ("lazy-open", ADVANCED_CONCURRENCY),
        ("idle-unload", ADVANCED_CONCURRENCY),
        #[cfg(feature = "backup")]
        ("backup-max-tasks", ADVANCED_CONCURRENCY),
        ("reason-threads", ADVANCED_CONCURRENCY),
        ("reason-max-inferred", ADVANCED_CONCURRENCY),
        ("auto-reason-max-delay", ADVANCED_CONCURRENCY),
        ("prewarm-interval", ADVANCED_CONCURRENCY),
    ];

    /// Every advanced flag keeps its name and parses as before, and `-h` leaves it out
    /// while `--help` lists it under its heading.
    #[test]
    fn advanced_flags_keep_their_names_and_values() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let cmd = Cli::command();
                let serve = cmd.find_subcommand("serve").unwrap();
                for (long, heading) in ADVANCED {
                    let arg = serve
                        .get_arguments()
                        .find(|a| a.get_long() == Some(long))
                        .unwrap_or_else(|| panic!("--{long}"));
                    assert_eq!(arg.get_help_heading(), Some(*heading), "--{long}");
                    assert!(arg.is_hide_short_help_set(), "--{long}");
                    assert!(!arg.is_hide_set(), "--{long}");
                }
                // no other flag of `serve` sits under an advanced heading
                let advanced = serve
                    .get_arguments()
                    .filter(|a| {
                        a.get_help_heading()
                            .is_some_and(|h| h.starts_with("Advanced: "))
                    })
                    .count();
                assert_eq!(advanced, ADVANCED.len());

                let args = vec![
                    "sparkles",
                    "serve",
                    "--max-rows",
                    "11",
                    "--max-rows-produced",
                    "12",
                    "--max-query-body-mb",
                    "13",
                    "--max-update-body-mb",
                    "14",
                    "--max-admin-body-mb",
                    "15",
                    "--max-upload-mb",
                    "16",
                    "--max-decompressed-mb",
                    "17",
                    "--max-result-mb",
                    "18",
                    "--max-export-mb",
                    "19",
                    "--stream-idle-timeout",
                    "20",
                    "--stream-transfer-timeout",
                    "21",
                    "--max-live-queries",
                    "22",
                    "--max-live-queries-per-principal",
                    "23",
                    "--view-pass-timeout",
                    "24",
                    "--reason-max-derived",
                    "25",
                    "--geo-grids",
                    "grids",
                    "--geo-op-vertices",
                    "26",
                    "--schema-max-entries",
                    "27",
                    "--schema-statistics-above",
                    "off",
                    "--query-admission-wait",
                    "28",
                    "--spill-max-mb",
                    "29",
                    "--query-spill-mb",
                    "30",
                    "--views-memory-mb",
                    "31",
                    "--reason-cache-triples",
                    "32",
                    "--geo-mb",
                    "33",
                    "--min-free-disk-mb",
                    "34",
                    "--max-mem-dataset-mb",
                    "35",
                    "--max-dataset-mb",
                    "36",
                    "--max-tasks",
                    "37",
                    "--max-clones",
                    "38",
                    "--open-threads",
                    "39",
                    "--lazy-open",
                    "--idle-unload",
                    "120",
                    "--reason-threads",
                    "40",
                    "--reason-max-inferred",
                    "41",
                    "--auto-reason",
                    "5",
                    "--auto-reason-max-delay",
                    "42",
                    "--prewarm-interval",
                    "43",
                    #[cfg(feature = "fmt")]
                    "--format-max-mb",
                    #[cfg(feature = "fmt")]
                    "44",
                    #[cfg(feature = "fmt")]
                    "--format-timeout",
                    #[cfg(feature = "fmt")]
                    "45",
                    #[cfg(feature = "fmt")]
                    "--format-memory-mb",
                    #[cfg(feature = "fmt")]
                    "47",
                    #[cfg(feature = "backup")]
                    "--backup-max-tasks",
                    #[cfg(feature = "backup")]
                    "46",
                ];
                let Cmd::Serve(s) = Cli::try_parse_from(args).unwrap().cmd else {
                    unreachable!()
                };
                assert_eq!(s.max_rows, 11);
                assert_eq!(s.max_rows_produced, 12);
                assert_eq!(s.max_query_body_mb, 13);
                assert_eq!(s.max_update_body_mb, 14);
                assert_eq!(s.max_admin_body_mb, 15);
                assert_eq!(s.max_upload_mb, 16);
                assert_eq!(s.max_decompressed_mb, 17);
                assert_eq!(s.max_result_mb, 18);
                assert_eq!(s.max_export_mb, 19);
                assert_eq!(s.stream_idle_timeout, Duration::from_secs(20));
                assert_eq!(s.stream_transfer_timeout, Some(Duration::from_secs(21)));
                assert_eq!(s.max_live_queries, 22);
                assert_eq!(s.max_live_queries_per_principal, 23);
                assert_eq!(s.view_pass_timeout, 24.0);
                assert_eq!(s.reason_max_derived, 25);
                assert_eq!(s.geo_grids.as_deref(), Some(std::path::Path::new("grids")));
                assert_eq!(s.geo_op_vertices, 26);
                assert_eq!(s.schema_max_entries, 27);
                assert_eq!(s.schema_statistics_above, state::StatisticsAbove(None));
                assert_eq!(s.query_admission_wait, 28.0);
                assert_eq!(s.spill_max_mb, Some(29));
                assert_eq!(s.query_spill_mb, 30);
                assert_eq!(s.views_memory_mb, Some(31));
                assert_eq!(s.reason_cache_triples, 32);
                assert_eq!(s.geo_mb, Some(33));
                assert_eq!(s.min_free_disk_mb, 34);
                assert_eq!(s.max_mem_dataset_mb, Some(35));
                assert_eq!(s.max_dataset_mb, 36);
                assert_eq!(s.max_tasks, Some(37));
                assert_eq!(s.max_clones, Some(38));
                assert_eq!(s.open_threads, Some(39));
                assert!(s.lazy_open);
                assert_eq!(s.idle_unload, Some(120));
                assert_eq!(s.reason_threads, Some(40));
                assert_eq!(s.reason_max_inferred, 41);
                assert_eq!(s.auto_reason_max_delay, Some(42.0));
                assert_eq!(s.prewarm_interval, 43.0);
                #[cfg(feature = "fmt")]
                {
                    assert_eq!(s.format_max_mb, 44);
                    assert_eq!(s.format_timeout, 45.0);
                    assert_eq!(s.format_memory_mb, Some(47));
                }
                #[cfg(feature = "backup")]
                assert_eq!(s.backup_max_tasks, Some(46));
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
