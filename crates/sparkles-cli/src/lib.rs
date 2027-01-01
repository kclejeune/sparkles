//! `sparkles` — Fuseki-compatible server and Jena-style command line tools
//! (`serve` ≈ fuseki-server, `load` ≈ tdb2.tdbloader, `query` ≈ tdb2.tdbquery / arq,
//! `update` ≈ tdb2.tdbupdate, `dump` ≈ tdb2.tdbdump, `compact`, `backup`, `stats`,
//! `infer` ≈ riot --infer, `shacl` ≈ jena `shacl validate`, `shex` ≈ jena `shex
//! validate|parse`).

// The handlers and tasks here need the proof that the server's state is `Send`, which
// descends through a store's snapshot into its cached counts, close to or past the default
// limit of 128.
#![recursion_limit = "256"]

mod cli;
mod cli_docs;
mod openapi;
mod prefixes;
mod tools;
mod ui;
mod version;

pub(crate) use cli::{Cli, Cmd};

#[cfg(feature = "mcp")]
use sparkles_assist::{ask, graphrag, ingest};
use sparkles_http::warm;
#[cfg(feature = "fmt")]
use sparkles_lsp::{fmt, lsp};
#[cfg(feature = "mcp")]
use sparkles_mcp::mcp;
#[cfg(feature = "memory")]
use sparkles_mcp::memory_cmd;
#[cfg(feature = "backup")]
use sparkles_runtime::backup;
#[cfg(feature = "graphql")]
use sparkles_runtime::graphql;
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
    server_memory, settings, shutdown, startup, state, transport, watches, write_validation,
};

use sparkles_http as http;
pub use ui::map_style_origin;

/// Inputs supplied by the executable. Construct the UI routes only when serving.
#[derive(Clone, Copy)]
pub struct Application {
    pub build: http::BuildInfo,
    pub profile: &'static str,
    pub features: &'static str,
    pub ui_routes: fn() -> http::ExtraRoutes,
}

impl Application {
    /// Mount the executable's UI alongside the enabled service routes.
    pub fn router(self, state: std::sync::Arc<state::AppState>) -> axum::Router {
        #[cfg(feature = "mcp")]
        sparkles_assist::install_hooks(&state);
        let extra = (self.ui_routes)();
        #[cfg(feature = "mcp")]
        let extra = extra
            .merge(sparkles_mcp::routes(&state))
            .merge(sparkles_assist::routes(&state));
        http::router_with_build(state, extra, self.build)
    }
}

use anyhow::{Result, bail};
use clap::FromArgMatches;
use cli::commands;
use cli::common::{LogFormat, cache_flags, rejected_exit, store_opts};
use sparkles::store::StoreOptions;
use std::process::ExitCode;

/// Run the `sparkles` CLI and server entrypoint.
///
/// It does not write the process environment. With the `embed-local` feature, a binary
/// calls `sparkles_embed::confine_candle_threads()` first, before it starts any thread, as
/// the `sparkles` binary does.
///
/// # Safety
///
/// For `serve`, `infer`, `reason run` and `reason export` this function sets an option of
/// the allocator that allocating threads read without synchronization. Call it only during
/// single-threaded process startup, before any other thread exists that could allocate.
pub unsafe fn main(app: Application) -> Result<ExitCode> {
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
    // SAFETY: the caller guarantees single-threaded startup, and nothing above starts a
    // thread
    unsafe { run(app) }.map_err(rejected_exit)
}

/// Parse the command line and run the command.
///
/// # Safety
///
/// No other thread may exist, see [`main`].
unsafe fn run(app: Application) -> Result<ExitCode> {
    let (mut command, mut matches, _catalog) =
        cli::target::exit_on_usage(cli::parse(std::env::args_os().collect()))?;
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
        .subcommand()
        .filter(|(name, _)| *name == "reason")
        .map_or(&matches, |(_, args)| args)
        .subcommand_matches("query")
        .map(cli::target::RemoteQueryFlags::from_matches)
        .unwrap_or_default();
    let serve_matches = matches.subcommand_matches("serve").map(|_| matches.clone());
    let config_matches = matches
        .subcommand_matches("config")
        .and_then(|m| m.subcommand())
        .map(|(_, m)| m.clone());
    let saved_login = matches
        .subcommand()
        .filter(|(name, _)| *name == "auth")
        .and_then(|(_, a)| a.subcommand_name())
        .is_some_and(|n| matches!(n, "login" | "logout" | "migrate" | "status"));
    let identity_sources = saved_login.then(|| matches.clone());
    let mut cli = Cli::from_arg_matches_mut(&mut matches)
        .unwrap_or_else(|err| cli::usage(err.format(&mut command)));
    cli::style::init(cli.color);
    if let Some(m) = config_matches {
        commands::config::inspect(cli, &m)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Cmd::Instance(args) = cli.cmd {
        commands::instance::run(args)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Cmd::Ui(args) = cli.cmd {
        commands::ui::run(app, args)?;
        return Ok(ExitCode::SUCCESS);
    }
    cli.tls
        .install(cli.non_interactive, identity_sources.as_ref());
    if let Some(m) = serve_matches {
        // SAFETY: only the command line has been parsed since `run` was entered, and the
        // caller guarantees that no other thread existed then. Telemetry, the query pool
        // and the prefault threads all start later.
        unsafe { alloc::limit_retention() };
        let plan = commands::serve::plan::compile(
            &mut cli,
            m.subcommand_matches("serve").unwrap(),
            false,
            false,
        )?;
        if let Cmd::Serve(args) = &mut cli.cmd
            && !args.dry_run
            && !args.config.is_empty()
        {
            args.resolver = Some(commands::serve::plan::resolver(m, &plan, args));
        }
        if matches!(&cli.cmd, Cmd::Serve(args) if args.dry_run) {
            serde_json::to_writer_pretty(std::io::stdout().lock(), &plan)?;
            println!();
            return Ok(ExitCode::SUCCESS);
        }
    } else {
        // Serve applies its resolved value before previewing declared settings.
        settings::prefixes::set_max(cli.store.max_prefixes);
    }
    // Resolve the facade before checking branch support or selecting a handler.
    #[cfg(feature = "reasoning")]
    let cli = {
        let mut cli = cli;
        if let Cmd::Reason { cmd } = cli.cmd {
            cli.cmd = cmd
                .route()
                .unwrap_or_else(|err| cli::usage(err.format(&mut command)));
        }
        cli
    };
    // `reason run` has become `infer` above; `reason export` stays on `Cmd::Reason`.
    #[cfg(feature = "reasoning")]
    let is_reason_export = matches!(
        cli.cmd,
        Cmd::Reason {
            cmd: commands::reason::ReasonCmd::Export(_)
        }
    );
    #[cfg(not(feature = "reasoning"))]
    let is_reason_export = false;
    if matches!(cli.cmd, Cmd::Infer(_)) || is_reason_export {
        // SAFETY: as for `serve`, only the command line has been parsed and routed. The
        // pools of the reasoner and the bulk build start later.
        unsafe { alloc::release_promptly() };
    }
    let update_target = match &cli.cmd {
        Cmd::Update(args) => Some(args.resolve(cli.branch.as_deref(), cli.store.commit_digests)?),
        _ => None,
    };
    commands::branch::set_branch(cli.branch.clone());
    // The commands that work on a branch of a database.
    let branch_capable = matches!(
        &cli.cmd,
        Cmd::Query(_)
            | Cmd::Update(_)
            | Cmd::Load(_)
            | Cmd::Dump(_)
            | Cmd::Log(_)
            | Cmd::Diff(_)
            | Cmd::Snapshot { .. }
            | Cmd::Compact(_)
            | Cmd::Stats(_)
            | Cmd::Clone(_)
            | Cmd::Export(_)
            | Cmd::Patch(_)
            | Cmd::Revert(_)
            | Cmd::CherryPick(_)
            | Cmd::Git {
                cmd: commands::git::GitCmd::Export { .. } | commands::git::GitCmd::WriteTree { .. },
            }
    );
    #[cfg(feature = "cypher")]
    let branch_capable = branch_capable || matches!(&cli.cmd, Cmd::Cypher(_));
    #[cfg(feature = "backup")]
    let branch_capable = branch_capable
        || matches!(
            &cli.cmd,
            Cmd::Backup(commands::backup::BackupArgs {
                cmd: Some(commands::backup::BackupCmd::Create { .. }),
                ..
            })
        );
    #[cfg(feature = "memory")]
    let branch_capable = branch_capable
        || matches!(
            &cli.cmd, Cmd::Memory(args) if matches!(args.cmd, memory_cmd::MemoryCmd::Assert { .. }
                | memory_cmd::MemoryCmd::Sync { .. } | memory_cmd::MemoryCmd::Import { .. })
        );
    if commands::branch::branch().is_some() && !branch_capable {
        bail!("this command does not take --branch");
    }
    // bulk loads merge a file per batch, and a server holds the files of every dataset
    sparkles::disk::raise_open_file_limit();
    // progress logging for long-running commands, quiet output for query tools
    let default_filter = match &cli.cmd {
        // the bar of a load on a terminal replaces the messages of its phases
        Cmd::Load(args)
            if args.quiet || (args.server.is_none() && commands::load::draws_progress()) =>
        {
            "warn"
        }
        // the same holds for a compaction
        Cmd::Compact(args) if args.quiet.quiet || commands::load::draws_progress() => "warn",
        Cmd::Serve(_) | Cmd::Load(_) | Cmd::Compact(_) => {
            "sparkles=info,sparkles_server=info,tower_http=warn"
        }
        Cmd::Dataset { .. } | Cmd::Branch { .. } | Cmd::Merge(_) => "warn,sparkles::audit=info",
        _ => "warn",
    };
    let filter = if cli::report::structured()
        && !matches!(cli.cmd, Cmd::Serve(_))
        && !matches!(cli.log_format, LogFormat::Json)
    {
        "off".into()
    } else {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| default_filter.into())
    };
    let otel_settings = match &cli.cmd {
        Cmd::Serve(args) => args.otel_settings(),
        _ => otel::Settings::default(),
    };
    let otel_guard = otel::init(&otel_settings)?;
    {
        use tracing_subscriber::prelude::*;
        let fmt = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
        let fmt = match cli.log_format {
            LogFormat::Text => fmt.with_ansi(cli::style::stderr_enabled()).boxed(),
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
    // CRS definitions may reference a grid by name. Register grids first.
    if let Cmd::Serve(args) = &cli.cmd
        && let Some(dir) = &args.geo_grids
    {
        #[cfg(feature = "geo")]
        sparkles::geo::crs::register_grid_dir(dir)
            .map_err(|e| anyhow::anyhow!("--geo-grids {}: {e}", dir.display()))?;
        #[cfg(not(feature = "geo"))]
        anyhow::bail!(
            "--geo-grids {} requires a build with geo support",
            dir.display()
        );
    }
    if let Some(path) = &cli.geo_crs {
        geo::register_crs_file(path)?;
    }
    let opts = store_opts(&cli.store);
    if let Cmd::Update(args) = cli.cmd {
        return args.run(
            update_target.expect("the update target was resolved"),
            opts,
            cli.store.no_validate,
            cli.store.aggregate_errors.as_deref(),
        );
    }
    run_command(
        app,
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
    app: Application,
    cli: Cli,
    opts: StoreOptions,
    otel_guard: otel::Guard,
    #[cfg(any(feature = "shacl", feature = "shex"))] settings_server_explicit: bool,
    #[cfg(feature = "auth")] remote_query_flags: cli::target::RemoteQueryFlags,
) -> Result<()> {
    let flags = cache_flags(&cli.store);
    let no_validate = cli.store.no_validate;
    match cli.cmd {
        Cmd::Serve(args) => commands::serve::run(
            *args,
            commands::serve::ServeContext {
                app,
                memory_profile: cli.store.memory_profile,
                cache_sizes: server_memory::cache_sizes(&flags),
                derived_table_cache_bytes: server_memory::derived_table_cache_bytes(&flags),
                aggregate_errors_explicit: cli.store.aggregate_errors.is_some(),
                opts,
                otel_guard,
                _marker: std::marker::PhantomData,
            },
        ),
        #[cfg(feature = "mcp")]
        Cmd::Mcp(args) => mcp::run_with_hooks(
            args,
            opts,
            sparkles_assist::mcp_hooks(),
            sparkles_assist::assist_hooks(),
        ),
        #[cfg(feature = "mcp")]
        Cmd::Ask(args) => ask::run_cli(args, opts),
        #[cfg(feature = "mcp")]
        Cmd::Ingest(args) => ingest::cli::run_cli(args, opts),
        #[cfg(feature = "memory")]
        Cmd::Memory(args) => memory_cmd::run_with_hooks(
            args,
            opts,
            sparkles_assist::mcp_hooks(),
            sparkles_assist::assist_hooks(),
        ),
        #[cfg(feature = "memory")]
        Cmd::Graphrag(args) => graphrag::cli::run(args, opts),
        #[cfg(feature = "fmt")]
        Cmd::Fmt(args) => fmt::run(args),
        #[cfg(feature = "fmt")]
        Cmd::Lint(args) => fmt::lint::run(args),
        #[cfg(feature = "fmt")]
        Cmd::Lsp(args) => lsp::run(args, sparkles::io::well_known_prefixes),
        Cmd::Version { verbose, format } => version::print(app, verbose, format == "json"),
        Cmd::Openapi { format } => openapi::print(format),
        Cmd::Completions(args) => cli_docs::completions(args, cli::command()),
        Cmd::Man(args) => cli_docs::man(args, cli::man_command()),
        Cmd::Shex(args) => commands::shex::run(args, opts),
        Cmd::Tools(cmd) => tools::run(cmd, opts),
        Cmd::Config(_) | Cmd::Ui(_) | Cmd::Instance(_) => unreachable!("handled before startup"),
        Cmd::Csv(args) => commands::csv::run(args),
        Cmd::Map(args) => commands::map::run(args, opts),
        Cmd::Load(args) => commands::load::run(
            args,
            opts,
            no_validate,
            cli.store.vocab_codec,
            cli.store.no_patterns,
        ),
        Cmd::Query(args) => commands::query::run(
            args,
            opts,
            cli.branch.as_deref(),
            cli.store.aggregate_errors.as_deref(),
            #[cfg(feature = "auth")]
            remote_query_flags,
        ),
        Cmd::Update(_) => unreachable!("update has its own dispatch"),
        Cmd::Patch(args) => commands::patch::run(args, opts, no_validate),
        #[cfg(feature = "auth")]
        Cmd::Auth { cmd } => auth::cli::run(cmd),
        Cmd::Index { cmd } => commands::index::run(cmd, opts),
        Cmd::Log(args) => commands::log::run(args),
        Cmd::Dump(args) => commands::dump::run(args, opts),
        Cmd::Snapshot { cmd } => commands::snapshot::run(cmd, opts),
        Cmd::Algo { cmd } => commands::algo::run(cmd, opts),
        #[cfg(feature = "ontology")]
        Cmd::Ontology { cmd } => commands::ontology::run(cmd, opts),
        #[cfg(feature = "ontology")]
        Cmd::Robot { cmd } => commands::robot::run(cmd, opts),
        Cmd::Queries(cmd) => commands::queries::run(cmd, opts),
        #[cfg(feature = "graphql")]
        Cmd::Graphql(args) => graphql::run(args, opts),
        #[cfg(feature = "cypher")]
        Cmd::Cypher(args) => commands::cypher::run(args, opts, cli.branch.as_deref()),
        Cmd::Diff(args) => commands::diff::run(args, opts),
        Cmd::History(args) => commands::history::run(args, opts),
        #[cfg(any(feature = "shacl", feature = "shex"))]
        Cmd::Validation(args) => commands::validation::run(args, opts),
        Cmd::Quota(args) => commands::quota::run(args, opts),
        Cmd::Prefixes(args) => prefixes::run(args),
        Cmd::Settings(args) => commands::settings::run(
            args,
            #[cfg(any(feature = "shacl", feature = "shex"))]
            opts,
            #[cfg(any(feature = "shacl", feature = "shex"))]
            settings_server_explicit,
        ),
        Cmd::Secrets(args) => commands::secrets::run(args),
        Cmd::Notify(args) => commands::notify::run(args),
        Cmd::Running(args) => commands::running::run(args),
        Cmd::Tasks(args) => commands::tasks::run(args),
        Cmd::Models(args) => commands::models::run(args),
        Cmd::Native(args) => args.run(),
        Cmd::LocalSettings(args) => args.run(opts),
        Cmd::Catalog(args) => commands::catalog::run(args, opts),
        Cmd::Dataset { cmd } => commands::dataset::run(cmd, opts),
        #[cfg(feature = "auth")]
        Cmd::Source(args) => commands::resources::run(args),
        Cmd::Compaction(args) => commands::compaction::run(args, opts),
        Cmd::Views(args) => commands::views::run(args, opts),
        Cmd::Analysis(args) => commands::analysis::run(args, opts),
        #[cfg(feature = "auth")]
        Cmd::Ping(args) => commands::ping::run(args),
        Cmd::DescribeSettings(args) => commands::describe::run(args, opts),
        Cmd::Compact(args) => {
            commands::compact::run(args, opts, cli.store.vocab_codec, cli.store.no_patterns)
        }
        #[cfg(feature = "backup")]
        Cmd::Repo { cmd } => commands::backup::run_repo(cmd),
        Cmd::Replication(cmd) => replication::cli::run(cmd),
        Cmd::Backup(args) => commands::backup::run(args, opts),
        Cmd::Clone(args) => commands::clone::run(args, opts),
        Cmd::Export(args) => commands::clone::export(args, opts),
        Cmd::Check(args) => commands::check::run(args),
        Cmd::Migrate(args) => commands::migrate::run(args),
        Cmd::Branch { cmd } => commands::branch::run_branch(cmd, opts),
        Cmd::Git { cmd } => commands::git::run(cmd, opts),
        Cmd::Merge(args) => commands::branch::run_merge_exit(args, opts),
        Cmd::Revert(args) => commands::branch::run_revert(args, opts),
        Cmd::CherryPick(args) => commands::branch::run_cherry_pick(args, opts),
        Cmd::Stats(args) => commands::stats::run(args, opts),
        #[cfg(feature = "reasoning")]
        Cmd::Reason {
            cmd: commands::reason::ReasonCmd::Export(args),
        } => commands::infer::export(*args, opts),
        #[cfg(feature = "reasoning")]
        Cmd::Reason { .. } => unreachable!("reason was routed before dispatch"),
        Cmd::Infer(args) => commands::infer::run(args, opts, no_validate),
        Cmd::Schema(args) => commands::schema::run(args, opts),
        Cmd::Shacl(args) => commands::shacl::run(args, opts),
    }
}
