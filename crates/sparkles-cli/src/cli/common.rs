//! Shared CLI helpers: store options, write-time validation opening/reporting, remote
//! dataset naming, and memory-profile flag parsing.

#[cfg(test)]
use super::Cli;
use super::StoreArgs;
use super::commands::branch;
use crate::{auth, server_memory, write_validation};
use anyhow::{Context, Result, bail};
use sparkles::io::Source;
use sparkles::store::{Store, StoreOptions};
use std::path::{Path, PathBuf};
#[cfg(any(feature = "reasoning", feature = "shacl"))]
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum LogFormat {
    Text,
    Json,
}

pub(crate) fn report_index_overrides(
    store: &Store,
    vocab_codec: Option<sparkles::builder::VocabCodec>,
    no_patterns: bool,
) {
    let saved = store.index_settings_layer();
    if let (Some(requested), Some(saved)) = (vocab_codec, saved.vocab_codec)
        && requested != saved
    {
        progress_note!(
            "dataset index settings choose vocabulary codec {saved}. The --vocab-codec {requested} flag supplies the default"
        );
    }
    if no_patterns && saved.patterns == Some(true) {
        progress_note!(
            "dataset index settings enable predicate patterns. The --no-patterns flag supplies the default"
        );
    }
}

pub(crate) fn cache_flags(cli: &StoreArgs) -> server_memory::CacheFlags {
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

pub(crate) fn store_opts(cli: &StoreArgs) -> StoreOptions {
    let flags = cache_flags(cli);
    #[cfg(feature = "reasoning")]
    sparkles_reasoner::tables::set_capacity(server_memory::derived_table_cache_bytes(&flags));
    let vector_memory_mb = cli
        .vector_memory_mb
        .unwrap_or_else(server_memory::default_vector_memory_mb);
    sparkles::vector::set_budget(vector_memory_mb << 20);
    let sizes = server_memory::cache_sizes(&flags);
    sparkles::algo::pool::configure(cli.algo_threads, cli.algo_max_threads_per_call);
    let algo_cache_mb = cli
        .algo_cache_mb
        .unwrap_or_else(server_memory::default_algo_cache_mb);
    sparkles::algo::cache::set_limit(algo_cache_mb << 20);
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
        group_commit: {
            let (on, warning) = group_commit_setting(std::env::var("SPARKLES_GROUP_COMMIT").ok());
            if let Some(w) = warning {
                tracing::warn!(target: "sparkles::server", "{w}");
            }
            on
        },
        change_log: !cli.no_change_log,
        change_log_max_bytes: cli.change_log_mb << 20,
        build: sparkles::builder::BuildOptions {
            patterns: !cli.no_patterns,
            pattern_bytes: cli
                .pattern_memory_mb
                .unwrap_or_else(server_memory::default_pattern_memory_mb)
                << 20,
            vocab_codec: cli.vocab_codec,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Print validation findings even when earlier commits make the result partial.
pub(crate) fn rejected_exit(e: anyhow::Error) -> anyhow::Error {
    #[cfg(feature = "auth")]
    let e = if let Some(owner) = sparkles_runtime::config::session::discover(&e) {
        use sparkles_runtime::config::session::Running;
        let target = match owner {
            Running::Server(base) => base,
            Running::Desktop(owner) => owner.target(),
        };
        e.context(format!(
            "Connect to running local server with --server {target}"
        ))
    } else {
        e
    };
    let partial = e.is::<super::report::Partial>();
    if super::report::structured() {
        let (code, status, hint) = if partial {
            (
                "partial",
                super::report::PARTIAL,
                "Inspect completed changes before retrying.",
            )
        } else if matches!(
            e.downcast_ref::<sparkles::Error>(),
            Some(sparkles::Error::Rejected(_))
        ) {
            (
                "guard-refused",
                super::report::REFUSED,
                "Review the validation findings.",
            )
        } else if e.to_string().contains("receipt unknown") {
            ("unknown", 1, "Check the commit log before retrying.")
        } else {
            (
                "command-failed",
                1,
                "Check the command arguments and target.",
            )
        };
        super::report::fail(code, format_args!("{e:#}"), hint, status)
    }
    if let Some(sparkles::Error::Rejected(r)) = e.downcast_ref::<sparkles::Error>() {
        eprintln!("{e:#}");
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
        std::process::exit(if partial {
            super::report::PARTIAL
        } else {
            super::report::REFUSED
        });
    }
    if partial {
        eprintln!("{e:#}");
        std::process::exit(super::report::PARTIAL);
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

/// A limit of inferred triples from the command line, where 0 means none.
pub(crate) fn no_limit_if_zero(n: usize) -> usize {
    if n == 0 { usize::MAX } else { n }
}

/// ` · validation passed in 14 ms`: the write-time validation of a CLI write, for its
/// summary line (empty when the database is not validated).
pub(crate) fn validation_note(v: Option<&sparkles::guard::ValidationSummary>) -> String {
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

/// Open a database for a CLI write, with its write-time validation installed (unless
/// `--no-validate`, which skips it and says so).
pub(crate) fn open_for_write(
    loc: &Path,
    opts: StoreOptions,
    no_validate: bool,
    create: bool,
) -> Result<branch::Db> {
    if create && branch::branch().is_some() {
        bail!("--create requires the main branch");
    }
    open_local_write(opts, no_validate, |opts| {
        if create {
            Ok(Store::open(loc, opts)?.into())
        } else {
            branch::open_existing_db(loc, opts)
        }
    })
}

pub(crate) fn open_local_write(
    mut opts: StoreOptions,
    no_validate: bool,
    open: impl FnOnce(StoreOptions) -> Result<branch::Db>,
) -> Result<branch::Db> {
    if no_validate {
        opts.unvalidated_writes = true;
    }
    let store = open(opts)?;
    if no_validate {
        if store.guard_required() {
            progress_note!("warning: --no-validate: write-time validation is skipped");
        }
        return Ok(store);
    }
    write_validation::install(&store)?;
    Ok(store)
}

/// The dataset of a `--server` command, with the global `--branch` in the path form
/// (`ds@branch`) that every dataset endpoint takes.
pub(crate) fn remote_dataset(
    command: &str,
    server: Option<&str>,
    dataset: Option<&str>,
) -> Result<String> {
    if server.is_none() {
        bail!("give --loc (a local database) or --server URL --dataset NAME");
    }
    super::target::exit_on_usage(super::target::remote_dataset(
        dataset,
        branch::explicit_branch(),
        command,
    ))
}

#[cfg(not(feature = "auth"))]
pub(crate) fn remote_unavailable<T>() -> Result<T> {
    bail!("--server: built without the remote client (cargo feature \"auth\")")
}

#[cfg(not(feature = "auth"))]
pub(crate) fn no_remote<T>(_: &str, _: bool) -> Result<T> {
    remote_unavailable()
}

/// Percent-encode a single path segment or query value for remote CLI endpoints.
pub(crate) fn percent_encode(v: &str) -> String {
    percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Encode `(key, value)` query pairs using `NON_ALPHANUMERIC` percent-encoding.
pub(crate) fn encode_query_pairs(query: &[(String, String)]) -> String {
    query
        .iter()
        .map(|(k, v)| format!("{k}={}", percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Open a remote client and require `--dataset NAME`.
#[cfg(feature = "auth")]
pub(crate) fn open_remote_dataset<'a>(
    server: Option<&str>,
    dataset: Option<&'a str>,
    insecure_http: bool,
) -> Result<(crate::remote::Remote, &'a str)> {
    let ds = dataset.context("--dataset NAME is required with --server")?;
    let r = crate::remote::Remote::open(server, insecure_http)?;
    Ok((r, ds))
}

/// Send an HTTP request with an optional JSON body and check status through `Remote::check`.
#[cfg(feature = "auth")]
pub(crate) fn send_remote_request(
    r: &crate::remote::Remote,
    method: reqwest::Method,
    path: &str,
    dataset: Option<&str>,
    body: Option<&serde_json::Value>,
) -> Result<reqwest::blocking::Response> {
    send_remote_request_within(r, method, path, dataset, body, None)
}

/// [`send_remote_request`] that fails with a timeout when the whole answer takes longer
/// than `limit`.
#[cfg(feature = "auth")]
fn send_remote_request_within(
    r: &crate::remote::Remote,
    method: reqwest::Method,
    path: &str,
    dataset: Option<&str>,
    body: Option<&serde_json::Value>,
    limit: Option<std::time::Duration>,
) -> Result<reqwest::blocking::Response> {
    let mut req = r.req(method, path);
    if let Some(limit) = limit {
        req = req.timeout(limit);
    }
    if let Some(b) = body {
        req = req
            .header("content-type", "application/json")
            .body(b.to_string());
    }
    r.check(req.send(), dataset)
}

/// Send an HTTP request with an optional JSON body, check status, and parse a JSON body.
#[cfg(feature = "auth")]
pub(crate) fn send_remote_json(
    r: &crate::remote::Remote,
    method: reqwest::Method,
    path: &str,
    dataset: Option<&str>,
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value> {
    use crate::remote::JsonBody;
    send_remote_request(r, method, path, dataset, body)?.json_value()
}

/// `GET` a JSON answer, `None` when it did not arrive within `limit`.
#[cfg(feature = "auth")]
pub(crate) fn get_remote_json_within(
    r: &crate::remote::Remote,
    path: &str,
    dataset: Option<&str>,
    limit: Option<std::time::Duration>,
) -> Result<Option<serde_json::Value>> {
    use crate::remote::JsonBody;
    let answer = send_remote_request_within(r, reqwest::Method::GET, path, dataset, None, limit)
        .and_then(JsonBody::json_value);
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(e)
            if limit.is_some()
                && e.chain().any(|c| {
                    c.downcast_ref::<reqwest::Error>()
                        .is_some_and(reqwest::Error::is_timeout)
                }) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Open a remote client for `server`/`dataset` and send a request, returning the checked
/// response.
#[cfg(feature = "auth")]
fn remote_dataset_request(
    server: Option<&str>,
    dataset: Option<&str>,
    insecure_http: bool,
    method: &str,
    path_fn: impl FnOnce(&str) -> String,
    body: Option<&serde_json::Value>,
) -> Result<reqwest::blocking::Response> {
    let method = reqwest::Method::from_bytes(method.as_bytes())?;
    let (r, ds) = open_remote_dataset(server, dataset, insecure_http)?;
    let path = path_fn(ds);
    send_remote_request(&r, method, &path, Some(ds), body)
}

/// Open a remote client for `server`/`dataset` and send a JSON request, or refuse cleanly
/// when compiled without the `auth` feature.
pub(crate) fn remote_dataset_json(
    server: Option<&str>,
    dataset: Option<&str>,
    insecure_http: bool,
    method: &str,
    path_fn: impl FnOnce(&str) -> String,
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value> {
    #[cfg(feature = "auth")]
    {
        use crate::remote::JsonBody;
        remote_dataset_request(server, dataset, insecure_http, method, path_fn, body)?.json_value()
    }
    #[cfg(not(feature = "auth"))]
    {
        let _ = (server, dataset, insecure_http, method, path_fn, body);
        remote_unavailable()
    }
}

/// The server's own message when `error` is its refusal with this status and `code`.
#[cfg(feature = "reasoning")]
pub(crate) fn remote_refusal(error: &anyhow::Error, status: u16, code: &str) -> Option<String> {
    #[cfg(feature = "auth")]
    {
        error
            .downcast_ref::<crate::remote::RemoteError>()
            .filter(|e| e.status == status && e.code.as_deref() == Some(code))
            .map(|e| e.message.clone())
    }
    #[cfg(not(feature = "auth"))]
    {
        let _ = (error, status, code);
        None
    }
}

/// Open a remote client for `server`/`dataset`, send a request whose response is text,
/// and optionally extract one response header.
#[cfg(feature = "ontology")]
pub(crate) fn remote_dataset_text(
    server: Option<&str>,
    dataset: Option<&str>,
    insecure_http: bool,
    method: &str,
    path_fn: impl FnOnce(&str) -> String,
    body: Option<&serde_json::Value>,
    header: Option<&str>,
) -> Result<(String, Option<String>)> {
    #[cfg(feature = "auth")]
    {
        let resp = remote_dataset_request(server, dataset, insecure_http, method, path_fn, body)?;
        let hdr = header.and_then(|name| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        });
        Ok((resp.text()?, hdr))
    }
    #[cfg(not(feature = "auth"))]
    {
        let _ = (
            server,
            dataset,
            insecure_http,
            method,
            path_fn,
            body,
            header,
        );
        remote_unavailable()
    }
}

/// Open a remote client for `server`/`dataset` and send a request whose response body is
/// ignored (such as a 204 No Content `DELETE`).
pub(crate) fn remote_dataset_empty(
    server: Option<&str>,
    dataset: Option<&str>,
    insecure_http: bool,
    method: &str,
    path_fn: impl FnOnce(&str) -> String,
    body: Option<&serde_json::Value>,
) -> Result<()> {
    #[cfg(feature = "auth")]
    {
        remote_dataset_request(server, dataset, insecure_http, method, path_fn, body)?;
        Ok(())
    }
    #[cfg(not(feature = "auth"))]
    {
        let _ = (server, dataset, insecure_http, method, path_fn, body);
        remote_unavailable()
    }
}

/// Fail unless `loc` is an existing database directory, for the commands that read or
/// change a database and must not create one where a path is mistyped.
pub(crate) fn require_database(loc: &Path) -> Result<()> {
    if !loc.join("CURRENT").exists() {
        bail!("{} is not a database directory", loc.display());
    }
    Ok(())
}

/// The dataset of an existing database directory, set up as the server sets it up
/// (`sparkles::Dataset::open_with`). A directory that is not a database is an error,
/// and nothing is created, also when the directory goes away between the check and
/// the open (`Dataset::open_existing_with`).
pub(crate) fn open_dataset(loc: &Path, opts: StoreOptions) -> Result<sparkles::Dataset> {
    require_database(loc)?;
    Ok(sparkles::Dataset::open_existing_with(loc, opts)?)
}

/// A local index build reports packed vectors or geometry literal diagnostics
/// from the base. Pay for the first base here only if the load left none.
pub(crate) fn prepare_index_base(ds: &sparkles::Dataset) -> Result<()> {
    let snap = ds.snapshot();
    if snap.generation.meta.quads == 0 && !snap.is_empty() {
        drop(snap);
        ds.compact()?;
    }
    Ok(())
}

/// The store of an existing database directory, as [`open_dataset`] opens it.
#[cfg(feature = "text")]
pub(crate) fn open_store(loc: &Path, opts: StoreOptions) -> Result<sparkles::store::Store> {
    require_database(loc)?;
    Ok(sparkles::store::Store::open_existing(loc, opts, None)?)
}

/// A database directory, or the given files loaded into an in-memory store.
pub(crate) fn open_or_load(
    loc: Option<PathBuf>,
    data: &[PathBuf],
    opts: StoreOptions,
) -> Result<branch::Db> {
    Ok(match loc {
        Some(l) => branch::open_db(&l, opts)?,
        None => {
            if branch::branch().is_some() {
                bail!("--branch needs a database (--store)");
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

#[cfg(any(feature = "reasoning", feature = "shacl"))]
pub(crate) fn validation_timeout(seconds: Option<f64>) -> Option<Duration> {
    seconds.map(|seconds| {
        if let Ok(duration) = Duration::try_from_secs_f64(seconds)
            && Instant::now().checked_add(duration).is_some()
        {
            return duration;
        }
        crate::cli::report::invalid(format_args!(
            "error: --timeout must be a finite, representable number of nonnegative seconds"
        ))
    })
}

/// Whether persistent stores group commits: on unless `SPARKLES_GROUP_COMMIT` is `off`,
/// `false`, `no` or `0`. `on`, `true`, `yes`, `1` and an empty value keep it on. Any other
/// value keeps it on too, with a warning to log, so a typo in an attempt to turn it off is
/// not silent.
pub(crate) fn group_commit_setting(env: Option<String>) -> (bool, Option<String>) {
    let v = env.as_deref().map(|v| v.trim().to_ascii_lowercase());
    match v.as_deref() {
        None | Some("" | "on" | "true" | "yes" | "1") => (true, None),
        Some("off" | "false" | "no" | "0") => (false, None),
        Some(_) => {
            let v = env.as_deref().unwrap_or_default();
            (
                true,
                Some(format!(
                    "SPARKLES_GROUP_COMMIT={v} is not recognised, so group commit stays on; use off to turn it off"
                )),
            )
        }
    }
}

/// Check all input selectors before any of them can consume stdin.
pub(crate) fn single_stdin<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> Result<()> {
    if paths
        .into_iter()
        .filter(|p| p.as_os_str() == "-")
        .nth(1)
        .is_some()
    {
        bail!("stdin can only be read once");
    }
    Ok(())
}

/// Read a text input, including an explicit stdin selector.
pub(crate) fn read_text(path: &Path) -> Result<String> {
    if path.as_os_str() == "-" {
        std::io::read_to_string(std::io::stdin().lock()).context("reading stdin")
    } else {
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
    }
}

#[cfg(test)]
mod group_options_tests {
    use super::*;

    #[test]
    fn group_commit_is_on_by_default_and_turned_off_by_variable() {
        assert_eq!(group_commit_setting(None), (true, None));
        for v in ["off", "OFF", "false", "no", " 0 "] {
            assert_eq!(group_commit_setting(Some(v.into())), (false, None), "{v}");
        }
        for v in ["on", "1", "true", "yes", ""] {
            assert_eq!(group_commit_setting(Some(v.into())), (true, None), "{v}");
        }
        // an unrecognised value keeps the default and says so
        for v in ["disabled", "none", "of"] {
            let (on, warning) = group_commit_setting(Some(v.into()));
            assert!(on, "{v}");
            assert!(warning.is_some_and(|w| w.contains(v)), "{v}");
        }
    }
}

#[cfg(test)]
mod server_memory_cli_tests {
    use super::*;
    use crate::THREAD_STACK;
    use clap::Parser;
    use sparkles::store::caches::CacheSizes;

    fn sizes(args: &[&str]) -> CacheSizes {
        let mut v = vec!["sparkles"];
        v.extend_from_slice(args);
        v.push("serve");
        // a large host, where the default profile keeps its built-in sizes
        server_memory::cache_sizes_for(
            &cache_flags(&Cli::try_parse_from(v).unwrap().store),
            Some(64 << 30),
        )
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
    fn derived_table_cache_flag_follows_the_profile_and_rejects_overflow() {
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(|| {
                for (profile, bytes) in [
                    ("default", sparkles_reasoner::tables::DEFAULT_CAPACITY),
                    ("small", 64 << 20),
                ] {
                    let cli =
                        Cli::try_parse_from(["sparkles", "--memory-profile", profile, "serve"])
                            .unwrap();
                    assert_eq!(
                        server_memory::derived_table_cache_bytes_for(
                            &cache_flags(&cli.store),
                            Some(64 << 30)
                        ),
                        bytes
                    );
                }
                let cli =
                    Cli::try_parse_from(["sparkles", "serve", "--derived-table-cache-mb", "0"])
                        .unwrap();
                assert_eq!(
                    server_memory::derived_table_cache_bytes(&cache_flags(&cli.store)),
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
                    server_memory::derived_table_cache_bytes(&cache_flags(&cli.store)),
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
