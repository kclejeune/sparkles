//! `sparkles query`: run a SPARQL query against a database, local files, or a remote server.

use super::branch;
#[cfg(feature = "auth")]
use super::views as views_cmd;
use crate::cli::common::open_or_load;
use crate::cli::report;
use crate::cli::target::{self as cli_target, QueryLocal, Selectors, Target};
#[cfg(feature = "auth")]
use crate::remote;
use crate::tools::jsonld::{Collector, JsonLd, JsonLdArgs};
use crate::{http, outbound, rdfs, tools};
use anyhow::{Context, Result, bail};
use serde_json::json;
use sparkles::sparql::QueryExecution;
use sparkles::sparql::progress::{Progress, ProgressSnapshot};
use sparkles::sparql::results::{self, SolutionsFormat};
use sparkles::sparql::{QueryKind, QueryOptions};
use sparkles::store::{Store, StoreOptions};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(clap::Args)]
pub struct QueryArgs {
    /// Database directory
    #[arg(long)]
    pub loc: Option<PathBuf>,
    /// Data files to query (loaded into memory)
    #[arg(long)]
    pub data: Vec<PathBuf>,
    /// File containing the query
    #[arg(long, visible_alias = "file", conflicts_with = "text")]
    pub query: Option<PathBuf>,
    /// Output format: text, json, jsonl, xml, csv, tsv, sparkles (graphs: ttl, nt, nq,
    /// trig, jsonld, rdfxml, trix, rt, rpb, rj). Local output defaults to a bounded
    /// preview on a terminal and full TSV or Turtle when redirected. An explicit
    /// format always prints the full answer. JSON Lines requires a local or live query.
    #[arg(long)]
    pub results: Option<String>,
    // the form of a CONSTRUCT or DESCRIBE result in JSON-LD
    #[command(flatten)]
    pub jsonld: JsonLdArgs,
    /// Engine execution mode. Both `auto` (the default) and `streaming` run through the
    /// cursor executor. Remote queries use the server default when omitted.
    #[arg(long, value_parser = ["streaming", "auto"])]
    pub execution: Option<String>,
    /// Print the query plan instead of executing
    #[arg(long)]
    pub explain: bool,
    /// Local explanation format. JSON includes the CLI version and the engine plan.
    #[arg(long, requires = "explain", value_parser = ["text", "json"])]
    pub plan_format: Option<String>,
    /// Follow the query on --server as a live query: print the result, then the rows
    /// each commit adds (+) and removes (-), or versioned JSON Lines with --results jsonl (legacy: json)
    #[arg(long, conflicts_with_all = ["explain", "at"])]
    pub live: bool,
    /// Print the executed plan and timing after the results
    #[arg(long)]
    pub time: bool,
    /// Profile the query's operators: report the slowest one every second while the query
    /// runs, then print each operator's rows, time, processor time, memory and spilled
    /// bytes, all on stderr (needs a local query)
    #[arg(long, conflicts_with_all = ["explain", "live"])]
    pub progress: bool,
    #[arg(long)]
    pub timeout: Option<f64>,
    /// Query a past state: N, commit:N, time:<RFC 3339>, snapshot:NAME (needs --loc)
    #[arg(long)]
    pub at: Option<String>,
    /// Budget for the estimated memory of intermediate results, in MiB (0: unlimited)
    #[arg(long, default_value_t = 0)]
    pub memory_mb: u64,
    /// Query string (if --query is not given)
    pub text: Option<String>,
    /// A server to send this to instead of a local database (with --dataset)
    /// Defaults to SPARKLES_SERVER when --loc and --data are absent.
    #[arg(long)]
    pub server: Option<String>,
    /// The dataset on --server
    #[arg(long)]
    pub dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    pub insecure_http: bool,
    /// Print the read receipt of a --server query as JSON on standard error: the commit,
    /// the evidence, the reasoning in effect and whether the answer is whole. With
    /// --results sparkles the answer's metadata holds it instead.
    #[arg(long, conflicts_with = "explain")]
    pub receipt: bool,
    /// RDFS on read: match the RDFS closure of each graph with respect to the schema
    /// in this file, as Fuseki's --rdfs does
    #[arg(long, value_name = "FILE", conflicts_with = "rdfs_graph")]
    pub rdfs: Option<PathBuf>,
    /// RDFS on read with the schema in this graph of the database: `default` or an IRI
    #[arg(long, value_name = "GRAPH")]
    pub rdfs_graph: Option<String>,
    /// Reasoning: `materialized` (the default) reads the inferred graph, `demand`
    /// derives the facts the query needs from the rules when it runs, without the
    /// inferred graph, and `false` reads the asserted data alone
    #[arg(long, value_name = "MODE", value_parser = ["materialized", "true", "demand", "false"])]
    pub reasoning: Option<String>,
    /// The rules of `--reasoning demand`: rdfs, rdfs-simple or owl-rl (default: the
    /// profile of the last materialization)
    #[arg(long, value_name = "PROFILE", conflicts_with = "rules")]
    pub profile: Option<String>,
    /// A Jena rule file for `--reasoning demand`, backward rules included
    #[arg(long, value_name = "FILE")]
    pub rules: Option<PathBuf>,
    /// The facts `--reasoning demand` may derive for the query, magic facts aside
    /// (default 1,000,000; 0: no limit)
    #[arg(long, value_name = "N")]
    pub max_derived: Option<usize>,
    /// How DESCRIBE describes a resource: cbd, scbd or outgoing (default: the
    /// database's setting, see `describe-settings`)
    #[arg(long, value_name = "MODE")]
    pub describe: Option<String>,
    /// DESCRIBE adds the rdfs:label and skos:prefLabel of the IRIs it links to
    #[arg(long)]
    pub describe_labels: bool,
    /// DESCRIBE adds the reifiers of the triples it describes
    #[arg(long)]
    pub describe_reifiers: bool,
    /// DESCRIBE writes at most this many triples per query (it can only lower the
    /// dataset's limit)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    pub describe_max_triples: Option<u64>,
    /// DESCRIBE follows blank nodes this many steps deep at most (it can only lower
    /// the dataset's limit)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub describe_max_depth: Option<u32>,
    // where SERVICE may connect in a local run (a --server applies its own policy)
    #[command(flatten)]
    pub outbound: outbound::OutboundArgs,
}

#[cfg(feature = "auth")]
fn query_to(
    target: remote::RemoteTarget,
    query: &str,
    accept: Option<&str>,
    fmt: &str,
    timeout: Option<f64>,
    params: &[(&str, String)],
    out: &mut dyn Write,
) -> Result<()> {
    use remote::{JsonBody, Remote};
    use reqwest::Method;
    let remote::RemoteTarget { base, dataset } = target;
    let r = Remote::open_base(base)?;
    let explain = accept.is_none();
    let (name, branch) = dataset
        .split_once('@')
        .map_or((dataset.as_str(), None), |(name, b)| (name, Some(b)));
    let mut path = format!(
        "/api/v1/datasets/{}/sparql",
        crate::cli::common::percent_encode(name)
    );
    if explain {
        path.push_str("/plan");
    }
    let mut q = form_urlencoded::Serializer::new(String::new());
    if let Some(branch) = branch {
        q.append_pair("branch", branch);
    }
    if let Some(t) = timeout {
        q.append_pair("timeout", &t.to_string());
    }
    for (k, v) in params {
        q.append_pair(k, v);
    }
    let q = q.finish();
    if !q.is_empty() {
        path.push('?');
        path.push_str(&q);
    }
    let req = if let Some(accept) = accept {
        r.req(Method::POST, &path)
            .header("content-type", "application/sparql-query")
            .header("accept", accept)
            .body(query.to_string())
    } else {
        r.req(Method::POST, &path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(
                form_urlencoded::Serializer::new(String::new())
                    .append_pair("query", query)
                    .finish(),
            )
    };
    let mut resp = r.check(req.send(), Some(&dataset))?;
    if explain {
        let j = resp.json_value()?;
        write_remote_explain(&j, fmt, crate::cli::style::Style::stdout(), out)?;
    } else {
        let media = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap_or_default()
            .trim();
        let permitted = accept.unwrap_or_default().split(',').any(|item| {
            let offer = item.split(';').next().unwrap_or_default().trim();
            offer.eq_ignore_ascii_case(media)
                || matches!(
                    (offer, media),
                    ("application/sparql-results+json", "application/json")
                        | (
                            "application/sparql-results+xml",
                            "application/xml" | "text/xml"
                        )
                )
        });
        if !permitted {
            bail!("unexpected result media type {media:?}");
        }
        let receipt = (params.iter().any(|(k, _)| *k == "receipt")
            && media != "application/x-sparkles+json")
            .then(|| {
                let header = resp.headers().get("sparkles-read-receipt");
                header.and_then(|v| v.to_str().ok()).map(str::to_string)
            });
        resp.copy_to(&mut *out)
            .context("query interrupted, stdout may contain partial output")?;
        out.flush()?;
        // the receipt speaks for the whole answer, so it follows the answer's end
        match receipt {
            Some(Some(receipt)) => eprintln!("{receipt}"),
            Some(None) => eprintln!(
                "no read receipt: the server does not support it, or streamed an answer that could still be cut short"
            ),
            None => {}
        }
    }
    out.flush()?;
    Ok(())
}

pub fn run(
    args: QueryArgs,
    opts: StoreOptions,
    branch_name: Option<&str>,
    aggregate_errors: Option<&str>,
    #[cfg(feature = "auth")] remote_query_flags: cli_target::RemoteQueryFlags,
) -> Result<()> {
    let QueryArgs {
        loc,
        data,
        query,
        results,
        jsonld,
        plan_format,
        execution,
        explain,
        live,
        time,
        progress,
        timeout,
        at,
        memory_mb,
        text,
        server,
        dataset,
        insecure_http,
        receipt,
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
    } = args;
    let jsonld = jsonld.plan()?;
    if jsonld.is_some() {
        if explain || live {
            bail!("--jsonld-mode applies to the result of a CONSTRUCT or DESCRIBE query");
        }
        tools::convert::jsonld_syntax(results.as_deref(), None)?;
    }
    let implicit = results.is_none() && jsonld.is_none();
    let fmt = match &jsonld {
        Some(_) => "jsonld".to_owned(),
        None => results.unwrap_or_else(|| "text".to_owned()),
    };
    let target = cli_target::exit_on_usage(
        Selectors {
            loc: loc.as_deref(),
            server: server.as_deref(),
            dataset: dataset.as_deref(),
            insecure_http,
        }
        .query(&data, branch_name, live, || {
            std::env::var_os("SPARKLES_SERVER")
        }),
    )?;
    crate::cli::common::single_stdin(data.iter().chain(&query).chain(&rdfs).chain(&rules))?;
    let read_query = || match (query, text) {
        (Some(f), _) => crate::cli::common::read_text(&f),
        (None, Some(t)) => Ok(t),
        _ => bail!("no query given"),
    };
    let local = match target {
        Target::Local(local) => local,
        #[cfg(feature = "auth")]
        Target::Remote(target) => {
            cli_target::exit_on_usage(remote_query_flags.validate(live))?;
            if plan_format.is_some() {
                bail!("--plan-format requires a local query");
            }
            if progress {
                bail!(
                    "--progress requires a local query. A server reports the progress of a query sent with Sparkles-Progress: true at /api/v1/server/queries/{{id}}"
                );
            }
            if live && !matches!(fmt.as_str(), "jsonl" | "json" | "text") {
                bail!("--live requires --results text, json or jsonl");
            }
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
            if let Some(m) = aggregate_errors {
                params.push(("aggregate-errors", m.to_string()));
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
            if receipt {
                params.push(("receipt", "true".into()));
            }
            if rules.is_some() {
                bail!("--rules needs a local database (--loc or --data), not --server");
            }
            let accept = (!explain)
                .then(|| remote::client::accept_for(&fmt))
                .transpose()?;
            let q = read_query()?;
            let Some(plan) = &jsonld else {
                return query_to(
                    target,
                    &q,
                    accept,
                    &fmt,
                    timeout,
                    &params,
                    &mut io::stdout().lock(),
                );
            };
            let mut body = Vec::new();
            query_to(target, &q, accept, &fmt, timeout, &params, &mut body)?;
            let result = Collector::read(plan, &body).context("reading the server's JSON-LD")?;
            return report::read_stdout(|out| result.finish(out));
        }
    };
    if at.is_some() && matches!(local, QueryLocal::Memory(_)) {
        bail!("--at requires --loc");
    }
    if receipt {
        bail!("--receipt requires --server");
    }
    let outbound = outbound.local_policy()?;
    let q = read_query()?;
    // The dataset's query defaults (RDFS on read, the inferred overlay and
    // DESCRIBE), as a server and the library apply them.
    let (ds, _main) = match local {
        QueryLocal::Store(loc) => branch::open_query_db(loc, opts)?,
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
    let mut qopts = QueryOptions {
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
        aggregate_errors: match aggregate_errors {
            Some(m) => Some(m.parse()?),
            None => defaults.aggregate_errors,
        },
        progress: progress.then(sparkles::sparql::progress::Progress::new),
        ..defaults
    };
    ds.select_describe_handler(&mut qopts);
    let _progress = qopts.progress.clone().map(ProgressReport::start);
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
    use sparkles::sparql::ExecutionMode;
    let mode = sparkles::sparql::choose_execution(&sparkles::sparql::Consumer {
        requested: execution
            .as_deref()
            .map(|name| ExecutionMode::parse(name).unwrap()),
        exact_total: !implicit && fmt == "text",
        plan: explain,
        ..Default::default()
    })?;
    if explain {
        let (sse, plan) = sparkles::sparql::explain(snap, &q, &qopts)?;
        return report::read_stdout(|out| {
            write_local_explain(
                &sse,
                &plan,
                plan_format.as_deref(),
                &fmt,
                crate::cli::style::Style::stdout(),
                out,
            )?;
            Ok(())
        });
    }
    let preview = implicit && io::stdout().is_terminal();
    let mut options = sparkles::sparql::cursor::CursorOptions::default();
    if preview {
        options.batch_rows = PREVIEW_LINES + 1;
    }
    let mut cursor = sparkles::sparql::query_execution(snap, &q, &qopts, &options, mode)?;
    if jsonld.is_some() && matches!(cursor.kind(), QueryKind::Select | QueryKind::Ask) {
        bail!("--jsonld-mode requires a CONSTRUCT or DESCRIBE query");
    }
    report::read_stdout(|out| {
        // ASK is a single value. Keep the legacy yes/no rendering when no
        // execution or format was requested, even when stdout is redirected.
        let table = fmt == "text"
            && (!implicit && mode == ExecutionMode::Eager
                || implicit && cursor.kind() == QueryKind::Ask && execution.is_none());
        if let Some(plan) = &jsonld {
            write_document(&mut cursor, plan, store, out)?;
        } else if preview {
            let mut bounded = Preview::new(out);
            let result = write_answer(&mut cursor, &fmt, table, store, &mut bounded);
            if bounded.truncated {
                cursor.close();
                if let Some(progress) = &qopts.progress {
                    // the preview is all that was asked for
                    progress.conclude(sparkles::sparql::progress::Outcome::Ok);
                }
                eprintln!(
                    "Preview truncated. Redirect stdout or specify --results for the full answer."
                );
                return Ok(());
            }
            result?;
            bounded.out.write_all(&bounded.line)?;
        } else {
            write_answer(&mut cursor, &fmt, table, store, out)?;
            // Keep the legacy separator outside the preview. A blank TSV line
            // in the serializer's output can itself be an unbound result.
            if !table
                && fmt != "jsonl"
                && matches!(cursor.kind(), QueryKind::Select | QueryKind::Ask)
            {
                writeln!(out)?;
            }
        }
        if time {
            let t = cursor.stats().timing;
            eprintln!(
                "\nparse {:.2} ms · plan {:.2} ms · exec {:.2} ms · total {:.2} ms",
                t.parse_ms, t.plan_ms, t.exec_ms, t.total_ms
            );
            if let QueryExecution::Eager(r) = &cursor {
                print_plan_stderr(r.result().plan());
            } else {
                eprintln!("{}", cursor.plan_json()?);
            }
        }
        Ok(())
    })
}

/// Write the graph that a query built as one JSON-LD document.
fn write_document(
    cursor: &mut QueryExecution,
    plan: &JsonLd,
    store: &Store,
    out: &mut impl Write,
) -> Result<()> {
    let mut document = Collector::new(plan, store.prefixes());
    match cursor {
        QueryExecution::Graph(c) => {
            while let Some(batch) = c.next_batch()? {
                for quad in batch.quads() {
                    document.push(quad.clone())?;
                }
            }
        }
        QueryExecution::Eager(r) | QueryExecution::Ask(r) => {
            let r = r.result();
            for t in r.triples() {
                document.push(t.clone().in_graph(oxrdf::GraphName::DefaultGraph))?;
            }
            for q in r.quads() {
                document.push(q.clone())?;
            }
        }
        QueryExecution::Select(_) => bail!("--jsonld-mode requires a CONSTRUCT or DESCRIBE query"),
    }
    document.finish(out)
}

/// Prints a query's progress on stderr while it runs, and its operators once it is
/// dropped, also when the query failed.
struct ProgressReport {
    progress: Arc<Progress>,
    stop: Option<std::sync::mpsc::Sender<()>>,
    printer: Option<std::thread::JoinHandle<()>>,
}

impl ProgressReport {
    fn start(progress: Arc<Progress>) -> Self {
        let (stop, stopped) = std::sync::mpsc::channel();
        let running = progress.clone();
        let printer = std::thread::spawn(move || {
            use std::sync::mpsc::RecvTimeoutError::Timeout;
            while stopped.recv_timeout(Duration::from_secs(1)) == Err(Timeout) {
                let now = running.snapshot();
                if now.outcome.is_some() {
                    continue;
                }
                let slowest = now.hotspots.first().map_or_else(String::new, |h| {
                    format!(" · {} {} {:.0}%", h.id, h.operator, h.share * 100.0)
                });
                eprintln!(
                    "running {:.1} s · {} rows{slowest}",
                    now.elapsed_ms as f64 / 1000.0,
                    now.rows_sent
                );
            }
        });
        Self {
            progress,
            stop: Some(stop),
            printer: Some(printer),
        }
    }
}

impl Drop for ProgressReport {
    fn drop(&mut self) {
        self.stop = None;
        if let Some(printer) = self.printer.take() {
            let _ = printer.join();
        }
        let _ = write_progress(&self.progress.snapshot(), &mut io::stderr().lock());
    }
}

/// The operators of a query as a table, indented as its plan, with the rank of the slowest.
fn write_progress(progress: &ProgressSnapshot, out: &mut impl Write) -> io::Result<()> {
    if progress.nodes.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "\n{:<40} {:>12} {:>10} {:>10} {:>12} {:>12}  state",
        "operator", "rows", "self ms", "cpu ms", "peak bytes", "spilled"
    )?;
    let shown = |value: Option<u64>| value.map_or_else(|| "-".into(), |v| v.to_string());
    for node in &progress.nodes {
        let level = node.id.matches('.').count();
        let name = format!("{:1$}{2}", "", level.min(16) * 2, node.operator);
        write!(
            out,
            "{name:<40} {:>12} {:>10.2} {:>10} {:>12} {:>12}  {}",
            node.rows,
            node.self_ms,
            node.cpu_ms
                .map_or_else(|| "-".into(), |ms| format!("{ms:.2}")),
            shown(node.memory_peak_bytes),
            shown(node.spilled_bytes),
            node.state.as_str(),
        )?;
        if let Some(rank) = progress.hotspots.iter().position(|h| h.id == node.id) {
            let spot = &progress.hotspots[rank];
            let mark = if spot.hot { "● " } else { "" };
            write!(out, "  {mark}#{} {:.0}%", rank + 1, spot.share * 100.0)?;
        }
        if let Some(ratio) = node.over_estimate {
            write!(out, "  ⚠ ×{ratio:.0} the estimate")?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn write_answer(
    cursor: &mut QueryExecution,
    fmt: &str,
    table: bool,
    store: &Store,
    out: &mut impl Write,
) -> Result<()> {
    if fmt == "jsonl" {
        return write_lines(cursor, out);
    }
    let solutions = matches!(cursor.kind(), QueryKind::Select | QueryKind::Ask);
    let format = || {
        cli_target::exit_on_usage(
            SolutionsFormat::from_name(if fmt == "text" { "tsv" } else { fmt }).ok_or_else(|| {
                cli_target::usage(
                    "query",
                    clap::error::ErrorKind::InvalidValue,
                    "unknown result --format",
                )
            }),
        )
    };
    match cursor {
        QueryExecution::Eager(r) | QueryExecution::Ask(r) => {
            let r = r.result();
            if solutions && table {
                return print_table(r, store, out);
            } else if solutions {
                results::write_solutions(r, format()?, &mut *out, None)?;
            } else {
                write_graph(r, fmt, store, out)?;
            }
        }
        QueryExecution::Select(c) => {
            results::write_cursor_solutions(c, format()?, &mut *out, None)?;
        }
        QueryExecution::Graph(c) => {
            if SolutionsFormat::from_name(fmt) == Some(SolutionsFormat::Sparkles) {
                results::write_cursor_graph_native_json(c, &mut *out, None, None)?;
            } else if let Some(format) = graph_syntax(fmt) {
                let prefixes = store.prefixes().into_iter().collect::<Vec<_>>();
                sparkles::sparql::cursor::graph::write_cursor_graph(
                    c, format, &mut *out, None, &prefixes,
                )?;
            } else {
                let format =
                    http::jena_formats::JenaFormat::from_name(fmt).context("unknown RDF format")?;
                results::write_cursor_jena_graph(c, format, &mut *out, None)?;
            }
        }
    }
    Ok(())
}

// Only complete UTF-8 lines reach the terminal. Refuse the next byte as soon
// as either budget runs out so the serializer stops pulling cursor batches.
const PREVIEW_LINES: usize = 21;
const PREVIEW_BYTES: usize = 16 * 1024;
struct Preview<W> {
    out: W,
    line: Vec<u8>,
    bytes: usize,
    lines: usize,
    truncated: bool,
}

impl<W: Write> Preview<W> {
    fn new(out: W) -> Self {
        Self {
            out,
            line: vec![],
            bytes: 0,
            lines: 0,
            truncated: false,
        }
    }
}
impl<W: Write> Write for Preview<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for part in buf.split_inclusive(|&b| b == b'\n') {
            if self.lines == PREVIEW_LINES || part.len() > PREVIEW_BYTES - self.bytes {
                self.truncated = true;
                return Err(io::Error::other("preview limit"));
            }
            self.bytes += part.len();
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                self.out.write_all(&self.line)?;
                self.line.clear();
                self.lines += 1;
            }
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

struct JsonLines<'a, W> {
    out: &'a mut W,
    count: u64,
}

impl<W: Write> JsonLines<'_, W> {
    // Only failures producing the next result are partial. Keep delivery
    // errors on the output path, including the closed-pipe handling.
    fn produced<T>(&self, result: sparkles::Result<T>) -> Result<T> {
        if self.count == 0 {
            return Ok(result?);
        }
        result.with_context(|| {
            report::Partial(format!("partial query after {} record(s)", self.count))
        })
    }

    fn emit(&mut self, kind: &str, value: serde_json::Value) -> Result<()> {
        report::line(
            self.out,
            &json!({"version": report::VERSION, "type": kind, "value": value}),
        )?;
        self.count += 1;
        Ok(())
    }
}

fn write_lines(cursor: &mut QueryExecution, out: &mut impl Write) -> Result<()> {
    let mut lines = JsonLines { out, count: 0 };
    let binding = |vars: &[String], row: &[Option<oxrdf::Term>]| {
        serde_json::Value::Object(
            vars.iter()
                .zip(row)
                .filter_map(|(v, t)| t.as_ref().map(|term| (v.clone(), results::term_json(term))))
                .collect(),
        )
    };
    match cursor {
        QueryExecution::Select(c) => {
            while let Some(batch) = lines.produced(c.next_batch())? {
                for i in 0..batch.len() {
                    let row = lines.produced(batch.row(i))?;
                    lines.emit("binding", binding(batch.variables(), row.values()))?;
                }
            }
        }
        QueryExecution::Graph(c) => {
            while let Some(batch) = lines.produced(c.next_batch())? {
                for quad in batch.quads() {
                    lines.emit("quad", json!(sparkles::annotations::nquads_line(quad)))?;
                }
            }
        }
        QueryExecution::Eager(r) | QueryExecution::Ask(r) => {
            let r = r.result();
            match r.kind {
                QueryKind::Ask => lines.emit("boolean", json!(r.boolean))?,
                QueryKind::Select => {
                    for i in 0..r.len() {
                        let row = lines.produced(r.row(i))?;
                        lines.emit("binding", binding(r.variables(), row.values()))?;
                    }
                }
                _ => {
                    for t in r.triples() {
                        lines.emit("quad", json!(format!("{t} .")))?;
                    }
                    for q in r.quads() {
                        lines.emit("quad", json!(sparkles::annotations::nquads_line(q)))?;
                    }
                }
            }
        }
    }
    let partial = cursor.stats().describe_truncated;
    let count = lines.count;
    report::line(
        out,
        &json!({
            "version": report::VERSION, "type": "summary", "count": count,
            "outcome": if partial { "partial" } else { "complete" }
        }),
    )?;
    if partial {
        out.flush()?;
        return Err(report::Partial("partial DESCRIBE result, limit reached".into()).into());
    }
    Ok(())
}

fn graph_syntax(name: &str) -> Option<oxrdfio::RdfFormat> {
    results::rdf_format_from_name(match name {
        "text" => "turtle",
        "json" => "jsonld",
        "xml" => "rdfxml",
        other => other,
    })
}

fn write_graph(
    r: &sparkles::sparql::QueryResult,
    fmt: &str,
    store: &Store,
    out: &mut impl Write,
) -> Result<()> {
    if SolutionsFormat::from_name(fmt) == Some(SolutionsFormat::Sparkles) {
        results::write_native_json(r, out, None, None)?;
    } else if let Some(f) = graph_syntax(fmt) {
        results::write_graph(r, f, &store.prefixes(), out)?;
    } else {
        let j = http::jena_formats::JenaFormat::from_name(fmt).context("unknown RDF format")?;
        results::write_jena_graph(r, j, out)?;
    }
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

/// Resolve styling for `--explain`: styled output is allowed only for explicit
/// or default text explain output, never when a non-text machine format was requested.
fn explain_style_for(
    plan_format: Option<&str>,
    fmt: &str,
    style: crate::cli::style::Style,
) -> crate::cli::style::Style {
    let is_text = match plan_format {
        Some(pf) => pf == "text",
        None => fmt == "text",
    };
    if is_text {
        style
    } else {
        crate::cli::style::Style::plain()
    }
}

fn write_local_explain(
    sse: &str,
    plan: &sparkles::sparql::PlanInfo,
    plan_format: Option<&str>,
    fmt: &str,
    style: crate::cli::style::Style,
    out: &mut impl Write,
) -> io::Result<()> {
    if plan_format == Some("json") || (plan_format.is_none() && fmt == "json") {
        write!(
            out,
            r#"{{"version":{},"type":"plan","execution":"cursor","plan":"#,
            report::VERSION
        )?;
        serde_json::to_writer(&mut *out, plan)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        writeln!(out, "}}")
    } else {
        let style = explain_style_for(plan_format, fmt, style);
        print_explain(sse, plan, style, out)
    }
}

/// Escape DEL (`\x7f`) and C1 control characters (`U+0080..=U+009F`) inside already
/// serialized JSON using valid RFC 8259 `\u00XX` escapes so human terminal output
/// neutralizes C1 control sequences without corrupting JSON syntax.
#[cfg(any(feature = "auth", test))]
fn escape_json_terminal_controls(json: &str) -> String {
    let needs_escape = |c: char| c == '\x7f' || ('\u{0080}'..='\u{009f}').contains(&c);
    if !json.chars().any(needs_escape) {
        return json.to_owned();
    }
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if needs_escape(c) {
            use std::fmt::Write as _;
            let _ = write!(out, "\\u{:04x}", c as u32);
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(any(feature = "auth", test))]
fn write_remote_explain(
    j: &serde_json::Value,
    fmt: &str,
    style: crate::cli::style::Style,
    out: &mut (impl Write + ?Sized),
) -> Result<()> {
    use crate::cli::style::sanitize_terminal_text;

    let is_text = fmt == "text";
    let style = explain_style_for(None, fmt, style);
    let raw_algebra = j["algebra"].as_str().unwrap_or_default();
    let plan_json = serde_json::to_string_pretty(&j["plan"])?;
    if style.is_enabled() {
        let algebra = sanitize_terminal_text(raw_algebra);
        let plan_pretty = escape_json_terminal_controls(&plan_json);
        writeln!(out, "{}", style.dim("SPARQL Algebra"))?;
        writeln!(out, "{}\n", style.dim(&algebra))?;
        write_json_ql_rewrite_summary(&j["plan"], style, out)?;
        writeln!(out, "{}", style.bold_accent("SPARQL Plan"))?;
        writeln!(out, "{plan_pretty}")?;
    } else if is_text {
        let algebra = sanitize_terminal_text(raw_algebra);
        let plan_pretty = escape_json_terminal_controls(&plan_json);
        writeln!(out, "{algebra}")?;
        write_json_ql_rewrite_summary(&j["plan"], style, out)?;
        writeln!(out, "{plan_pretty}")?;
    } else {
        writeln!(out, "{}", sanitize_terminal_text(raw_algebra))?;
        writeln!(out, "{plan_json}")?;
    }
    Ok(())
}

#[cfg(any(feature = "auth", test))]
fn write_json_ql_rewrite_summary(
    plan: &serde_json::Value,
    style: crate::cli::style::Style,
    out: &mut (impl Write + ?Sized),
) -> io::Result<()> {
    let mut entries = Vec::new();
    let mut stack = vec![plan];
    while let Some(node) = stack.pop() {
        if node["operator"].as_str() == Some("Rewrite") {
            let desc = node["description"].as_str().unwrap_or_default().to_owned();
            let patterns = node["counters"]["patterns"].as_u64().unwrap_or(0);
            let branches = node["counters"]["branches"].as_u64().unwrap_or(0);
            entries.push((desc, patterns, branches));
        }
        if let Some(children) = node["children"].as_array() {
            for child in children.iter().rev() {
                stack.push(child);
            }
        }
    }
    write_ql_rewrite_block(&entries, style, out)
}

fn write_ql_rewrite_summary(
    plan: &sparkles::sparql::PlanInfo,
    style: crate::cli::style::Style,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut entries = Vec::new();
    plan_walk(plan, |node, _| {
        if node.operator == "Rewrite" {
            let patterns = node
                .counters
                .as_ref()
                .and_then(|c| c.get("patterns"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let branches = node
                .counters
                .as_ref()
                .and_then(|c| c.get("branches"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            entries.push((node.description.clone(), patterns, branches));
        }
    });
    write_ql_rewrite_block(&entries, style, out)
}

fn write_ql_rewrite_block(
    entries: &[(String, u64, u64)],
    style: crate::cli::style::Style,
    out: &mut (impl Write + ?Sized),
) -> io::Result<()> {
    use crate::cli::style::sanitize_inline;

    if entries.is_empty() {
        return Ok(());
    }
    let total_patterns: u64 = entries.iter().map(|(_, p, _)| *p).sum();
    let total_branches: u64 = entries.iter().map(|(_, _, b)| *b).sum();
    let counts = if total_patterns > 0 || total_branches > 0 {
        let p_noun = if total_patterns == 1 {
            "pattern"
        } else {
            "patterns"
        };
        let b_noun = if total_branches == 1 {
            "branch"
        } else {
            "branches"
        };
        Some(format!(
            "{total_patterns} {p_noun} {} {total_branches} {b_noun}",
            if style.is_enabled() { "→" } else { "->" }
        ))
    } else {
        None
    };

    if style.is_enabled() {
        match counts {
            Some(c) => writeln!(
                out,
                "{}  {}",
                style.bold_rule("OWL 2 QL Rewriting"),
                style.dim(format!("({c})"))
            )?,
            None => writeln!(out, "{}", style.bold_rule("OWL 2 QL Rewriting"))?,
        }
    } else {
        match counts {
            Some(c) => writeln!(out, "OWL 2 QL Rewriting ({c})")?,
            None => writeln!(out, "OWL 2 QL Rewriting")?,
        }
    }

    let last = entries.len() - 1;
    for (i, (desc, _, _)) in entries.iter().enumerate() {
        let tee = if i == last { "└─" } else { "├─" };
        let clean = sanitize_inline(desc);
        if style.is_enabled() {
            writeln!(out, "  {} {clean}", style.dim(tee))?;
        } else {
            writeln!(out, "  {tee} {clean}")?;
        }
    }
    writeln!(out)
}

fn print_explain(
    sse: &str,
    plan: &sparkles::sparql::PlanInfo,
    style: crate::cli::style::Style,
    out: &mut impl Write,
) -> io::Result<()> {
    let sse = crate::cli::style::sanitize_terminal_text(sse);
    if !style.is_enabled() {
        writeln!(out, "{sse}\n")?;
        write_ql_rewrite_summary(plan, style, out)?;
        return print_plan(plan, out);
    }
    writeln!(out, "{}", style.dim("SPARQL Algebra"))?;
    writeln!(out, "{}\n", style.dim(&sse))?;
    write_ql_rewrite_summary(plan, style, out)?;
    writeln!(out, "{}", style.bold_accent("SPARQL Plan"))?;
    print_plan_styled(plan, style, out)
}

fn print_plan_styled(
    root: &sparkles::sparql::PlanInfo,
    style: crate::cli::style::Style,
    out: &mut impl Write,
) -> io::Result<()> {
    use crate::cli::style::sanitize_inline;

    // Non-recursive traversal preserves stack safety up to `MAX_PLAN_DEPTH`.
    let mut stack: Vec<(&sparkles::sparql::PlanInfo, Vec<bool>, bool)> = vec![(root, vec![], true)];
    while let Some((node, ancestors, is_last)) = stack.pop() {
        let prefix = if ancestors.is_empty() {
            String::new()
        } else {
            style.tree_prefix(&ancestors[..ancestors.len() - 1], is_last)
        };
        let clean_desc = sanitize_inline(&node.description);
        let desc = if clean_desc.is_empty() {
            String::new()
        } else {
            format!(" {clean_desc}")
        };
        let operator = sanitize_inline(&node.operator);
        writeln!(
            out,
            "{prefix}{}{desc}  {}{}{}{}{}",
            style.bold_accent(&operator),
            style.dim("[est "),
            style.code(node.estimated_rows),
            style.dim(" rows, cost "),
            style.code(node.estimated_cost),
            style.dim("]"),
        )?;
        let count = node.children.len();
        for (idx, child) in node.children.iter().enumerate().rev() {
            let child_last = idx + 1 == count;
            let mut next_ancestors = ancestors.clone();
            next_ancestors.push(!child_last);
            stack.push((child, next_ancestors, child_last));
        }
    }
    Ok(())
}

fn print_plan(p: &sparkles::sparql::PlanInfo, out: &mut impl Write) -> io::Result<()> {
    use crate::cli::style::sanitize_inline;

    let mut result = Ok(());
    plan_walk(p, |p, depth| {
        if result.is_err() {
            return;
        }
        result = writeln!(
            out,
            "{}{} {}  [est {} rows, cost {}]",
            "  ".repeat(depth),
            sanitize_inline(&p.operator),
            sanitize_inline(&p.description),
            p.estimated_rows,
            p.estimated_cost
        );
    });
    result
}

fn print_plan_stderr(p: &sparkles::sparql::PlanInfo) {
    use crate::cli::style::{Style, sanitize_inline};

    let style = Style::stderr();
    plan_walk(p, |p, depth| {
        let operator = sanitize_inline(&p.operator);
        let description = sanitize_inline(&p.description);
        if style.is_enabled() {
            eprintln!(
                "{}{} {}  {}{}{}{}{}{}{}",
                "  ".repeat(depth),
                style.bold_accent(&operator),
                description,
                style.dim("["),
                style.code(p.actual_rows),
                style.dim(" rows (est "),
                style.dim(p.estimated_rows),
                style.dim("), "),
                style.warn(format_args!("{:.2} ms", p.time_ms)),
                style.dim("]"),
            );
        } else {
            eprintln!(
                "{}{} {}  [{} rows (est {}), {:.2} ms]",
                "  ".repeat(depth),
                operator,
                description,
                p.actual_rows,
                p.estimated_rows,
                p.time_ms
            );
        }
    });
}

/// Jena-style text table (`ResultSetFormatter.out`).
pub(crate) fn print_table(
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
                let profile_request = match (profile, rules) {
                    (_, Some(f)) => Some(sparkles_reasoner::ProfileRequest::Explicit(
                        sparkles_reasoner::Profile::Rules(
                            std::fs::read_to_string(&f)
                                .with_context(|| format!("--rules {}", f.display()))?,
                        ),
                    )),
                    (Some(p), None) => Some(p.parse::<sparkles_reasoner::ProfileRequest>()?),
                    (None, None) => None,
                };
                let demand = sparkles::reasoning::Demand {
                    profile: None,
                    // zero lifts the limit
                    max_derived: max_derived.map(|n| if n == 0 { usize::MAX } else { n }),
                };
                let mode = match mode {
                    ReasoningMode::Auto(_) => ReasoningMode::Auto(demand),
                    _ => ReasoningMode::Demand(demand),
                };
                ds.inference_view_with_profile_request(mode, profile_request)?
                    .apply(&mut qopts);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn one_row_batches() -> QueryExecution {
        sparkles::sparql::query_execution(
            Store::in_memory(StoreOptions::default()).snapshot(),
            "SELECT ?v { VALUES ?v { 1 2 3 } }",
            &QueryOptions::default(),
            &sparkles::sparql::cursor::CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
            sparkles::sparql::ExecutionMode::Streaming,
        )
        .unwrap()
    }

    // Cancel the next pull or fail the next write once the first record is complete.
    #[derive(Default)]
    struct FirstRecord {
        bytes: Vec<u8>,
        cancel: Option<Arc<AtomicBool>>,
    }

    impl Write for FirstRecord {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.bytes.ends_with(b"\n") {
                return Err(io::Error::other("delivery failed"));
            }
            self.bytes.extend_from_slice(bytes);
            if self.bytes.ends_with(b"\n")
                && let Some(cancel) = &self.cancel
            {
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn json_lines_only_classify_producer_failures_after_output_as_partial() {
        let mut cursor = one_row_batches();
        let mut out = FirstRecord {
            cancel: Some(cursor.cancellation_token()),
            ..Default::default()
        };
        let error = write_lines(&mut cursor, &mut out).unwrap_err();
        let record: serde_json::Value = serde_json::from_slice(&out.bytes).unwrap();
        assert_eq!(record["type"], "binding");
        assert!(matches!(
            error.downcast_ref::<sparkles::Error>(),
            Some(sparkles::Error::Cancelled)
        ));
        assert!(error.is::<report::Partial>());

        let mut cursor = one_row_batches();
        cursor.cancellation_token().store(true, Ordering::Relaxed);
        let mut empty = Vec::new();
        let error = write_lines(&mut cursor, &mut empty).unwrap_err();
        assert!(empty.is_empty());
        assert!(!error.is::<report::Partial>());

        let error = write_lines(&mut one_row_batches(), &mut FirstRecord::default()).unwrap_err();
        assert!(error.to_string().contains("delivery failed"));
        assert!(!error.is::<report::Partial>());
    }

    #[test]
    fn preview_stops_at_complete_lines_even_when_a_scalar_spans_writes() {
        let mut preview = Preview::new(Vec::new());
        preview.write_all(b"a\n\xc3").unwrap();
        assert_eq!(preview.out, b"a\n");
        preview.write_all(b"\xa9\n").unwrap();
        let remaining = PREVIEW_BYTES - preview.bytes;
        preview.write_all(&vec![b'x'; remaining]).unwrap();
        assert!(preview.write_all(b"\n").is_err());
        assert!(preview.truncated);
        assert_eq!(preview.out, "a\né\n".as_bytes());
    }

    #[test]
    fn preview_stops_pulling_at_the_first_line_beyond_the_limit() {
        let mut preview = Preview::new(Vec::new());
        preview.write_all(&b"x\n".repeat(PREVIEW_LINES)).unwrap();
        assert!(!preview.truncated);
        assert!(preview.write_all(b"x").is_err());
        assert!(preview.truncated);
        assert_eq!(preview.out.len(), PREVIEW_LINES * 2);
    }

    #[test]
    fn explain_renders_plain_without_ansi_and_styled_with_plan_header() {
        use crate::cli::style::{Style, strip_ansi};

        let snap = Store::in_memory(StoreOptions::default()).snapshot();
        let (sse, plan) = sparkles::sparql::explain(
            snap,
            "SELECT ?s ?o WHERE { ?s <urn:p> ?o }",
            &QueryOptions::default(),
        )
        .unwrap();

        let mut plain_buf = Vec::new();
        print_explain(&sse, &plan, Style::plain(), &mut plain_buf).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(plain.contains("[est "));
        assert!(plain.contains(&sse));

        let mut styled_buf = Vec::new();
        print_explain(&sse, &plan, Style::styled(), &mut styled_buf).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(styled.contains("\x1b[1;36mSPARQL Plan\x1b[0m"));
        assert!(styled.contains('\x1b'));
        let stripped = strip_ansi(&styled);
        assert!(stripped.contains("SPARQL Plan\n"));
        assert!(stripped.contains("[est "));
    }

    #[test]
    fn explain_suppresses_styled_headers_for_machine_formats() {
        use crate::cli::style::Style;

        let snap = Store::in_memory(StoreOptions::default()).snapshot();
        let (sse, plan) = sparkles::sparql::explain(
            snap,
            "SELECT ?s ?o WHERE { ?s <urn:p> ?o }",
            &QueryOptions::default(),
        )
        .unwrap();

        // Local explain with non-text machine formats must emit zero ANSI and no styled headers.
        for fmt in ["tsv", "csv", "xml", "jsonl"] {
            let mut buf = Vec::new();
            write_local_explain(&sse, &plan, None, fmt, Style::styled(), &mut buf).unwrap();
            let text = String::from_utf8(buf).unwrap();
            assert!(!text.contains('\x1b'), "{fmt}: {text:?}");
            assert!(!text.contains("SPARQL Algebra"), "{fmt}: {text:?}");
            assert!(!text.contains("SPARQL Plan"), "{fmt}: {text:?}");
            assert!(text.contains(&sse), "{fmt}: {text:?}");
        }

        // Local explain with JSON format emits valid JSON envelope without ANSI.
        let mut json_buf = Vec::new();
        write_local_explain(&sse, &plan, None, "json", Style::styled(), &mut json_buf).unwrap();
        let json_text = String::from_utf8(json_buf).unwrap();
        assert!(!json_text.contains('\x1b'));
        let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(parsed["type"], "plan");

        // Remote explain with non-text formats must suppress styled headers and ANSI.
        let remote_doc = json!({
            "algebra": "(bgp (triple ?s <urn:p> ?o))",
            "plan": {"operator": "Scan", "estimatedRows": 1}
        });
        for fmt in ["json", "tsv", "csv", "xml"] {
            let mut buf = Vec::new();
            write_remote_explain(&remote_doc, fmt, Style::styled(), &mut buf).unwrap();
            let text = String::from_utf8(buf).unwrap();
            assert!(!text.contains('\x1b'), "remote {fmt}: {text:?}");
            assert!(!text.contains("SPARQL Algebra"), "remote {fmt}: {text:?}");
            assert!(!text.contains("SPARQL Plan"), "remote {fmt}: {text:?}");
            assert!(text.starts_with("(bgp (triple ?s <urn:p> ?o))\n"));
        }

        // Remote explain with text format still renders styled headers when style is enabled.
        let mut text_buf = Vec::new();
        write_remote_explain(&remote_doc, "text", Style::styled(), &mut text_buf).unwrap();
        let text = String::from_utf8(text_buf).unwrap();
        assert!(text.contains("\x1b[1;36mSPARQL Plan\x1b[0m"));
    }

    #[test]
    fn explain_sanitizes_control_sequences_in_remote_and_local_text_while_preserving_json() {
        use crate::cli::style::{Style, strip_ansi};

        let evil_algebra = "(bgp\n  (triple ?s <urn:p> \"\x1b[31mred\x1b]0;pwn\x07\u{9b}31m\"))";
        let remote_doc = json!({
            "algebra": evil_algebra,
            "plan": {"operator": "Scan\u{9b}1m", "description": "val\x1b]0;title\x07"}
        });

        for style in [Style::plain(), Style::styled()] {
            let mut buf = Vec::new();
            write_remote_explain(&remote_doc, "text", style, &mut buf).unwrap();
            let rendered = String::from_utf8(buf).unwrap();
            let stripped = strip_ansi(&rendered);
            assert!(
                !stripped.contains('\x1b'),
                "remote explain leaked ESC: {rendered:?}"
            );
            assert!(
                !stripped.contains('\x07'),
                "remote explain leaked BEL: {rendered:?}"
            );
            assert!(
                !stripped.contains('\u{9b}'),
                "remote explain leaked C1 CSI: {rendered:?}"
            );
            assert!(stripped.contains("\\u{1b}[31mred"));
            assert!(stripped.contains("\\u{9b}31m"));
            assert!(stripped.contains("\\u009b1m"));
            let plan_start = stripped.find("\n{\n").expect("plan JSON object") + 1;
            let parsed_plan: serde_json::Value =
                serde_json::from_str(&stripped[plan_start..]).unwrap();
            assert_eq!(parsed_plan, remote_doc["plan"]);
        }

        let snap = Store::in_memory(StoreOptions::default()).snapshot();
        let (_, mut plan) = sparkles::sparql::explain(
            snap,
            "SELECT ?s ?o WHERE { ?s <urn:p> ?o }",
            &QueryOptions::default(),
        )
        .unwrap();
        plan.operator = "Filter\x1b[31m".into();
        plan.description = "x = \"\x1b]0;pwn\x07\u{9b}31m\"".into();
        plan.children.clear();
        for style in [Style::plain(), Style::styled()] {
            let mut buf = Vec::new();
            write_local_explain(evil_algebra, &plan, Some("text"), "text", style, &mut buf)
                .unwrap();
            let rendered = String::from_utf8(buf).unwrap();
            let stripped = strip_ansi(&rendered);
            assert!(
                !stripped.contains('\x1b'),
                "local text explain leaked ESC: {rendered:?}"
            );
            assert!(
                !stripped.contains('\x07'),
                "local text explain leaked BEL: {rendered:?}"
            );
            assert!(
                !stripped.contains('\u{9b}'),
                "local text explain leaked C1 CSI: {rendered:?}"
            );
            assert!(stripped.contains("\\u{1b}[31m"));
        }

        // Machine JSON local explain preserves raw plan payload untouched.
        let mut json_buf = Vec::new();
        write_local_explain(
            evil_algebra,
            &plan,
            Some("json"),
            "json",
            Style::styled(),
            &mut json_buf,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&json_buf).unwrap();
        assert_eq!(parsed["plan"]["operator"], "Filter\x1b[31m");
        assert_eq!(parsed["plan"]["description"], plan.description);
    }

    #[test]
    fn remote_explain_json_preserves_valid_json_with_c1_controls() {
        use crate::cli::style::Style;

        let remote_doc = json!({
            "algebra": "(bgp (triple ?s <urn:p> ?o))\x1b[31m\u{009b}1m",
            "plan": {
                "operator": "Scan\u{009b}1m",
                "description": "val\x1b]0;title\x07\u{009b}31m"
            }
        });
        let expected_algebra =
            crate::cli::style::sanitize_terminal_text(remote_doc["algebra"].as_str().unwrap());
        let expected_plan_json = serde_json::to_string_pretty(&remote_doc["plan"]).unwrap();

        for style in [Style::plain(), Style::styled()] {
            let mut buf = Vec::new();
            write_remote_explain(&remote_doc, "json", style, &mut buf).unwrap();
            let rendered = String::from_utf8(buf).unwrap();
            let (algebra_part, plan_part) = rendered
                .split_once('\n')
                .expect("algebra line followed by plan json");
            let plan_part = plan_part.trim_end_matches('\n');
            assert_eq!(algebra_part, expected_algebra);
            assert!(!algebra_part.contains('\x1b'));
            assert!(!algebra_part.contains('\u{009b}'));
            assert!(algebra_part.contains("\\u{1b}[31m"));
            assert!(algebra_part.contains("\\u{9b}1m"));
            assert_eq!(plan_part, expected_plan_json);
            assert!(!plan_part.contains("\\u{9b}"));
            let parsed: serde_json::Value = serde_json::from_str(plan_part).unwrap();
            assert_eq!(parsed, remote_doc["plan"]);
            assert_eq!(parsed["operator"], "Scan\u{009b}1m");
        }
    }

    #[test]
    fn explain_renders_ql_rewriting_summary_when_rewrite_nodes_are_present() {
        use crate::cli::style::{Style, strip_ansi};
        use sparkles::sparql::PlanInfo;

        let mut counters = serde_json::Map::new();
        counters.insert("patterns".into(), 2.into());
        counters.insert("branches".into(), 5.into());
        let plan = PlanInfo {
            operator: "Union".into(),
            description: "rewritten query".into(),
            children: vec![PlanInfo {
                operator: "Rewrite".into(),
                description: "OWL 2 QL rewriting of 2 patterns into 5 branches".into(),
                counters: Some(counters),
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut plain_buf = Vec::new();
        print_explain("(union ...)", &plan, Style::plain(), &mut plain_buf).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(
            plain.contains("OWL 2 QL Rewriting (2 patterns -> 5 branches)\n"),
            "{plain}"
        );
        assert!(
            plain.contains("  └─ OWL 2 QL rewriting of 2 patterns into 5 branches\n"),
            "{plain}"
        );

        let mut styled_buf = Vec::new();
        print_explain("(union ...)", &plan, Style::styled(), &mut styled_buf).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(styled.contains("\x1b[1;35mOWL 2 QL Rewriting\x1b[0m"));
        assert!(
            strip_ansi(&styled).contains("OWL 2 QL Rewriting  (2 patterns → 5 branches)\n"),
            "{styled}"
        );
    }
}
