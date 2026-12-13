//! `sparkles query`: run a SPARQL query against a database, local files, or a remote server.

use super::branch;
#[cfg(feature = "auth")]
use super::views as views_cmd;
use crate::cli::common::open_or_load;
use crate::cli::target::{self as cli_target, QueryLocal, Selectors, Target};
#[cfg(feature = "auth")]
use crate::remote;
use crate::{http, outbound, rdfs, tools};
use anyhow::{Context, Result, bail};
use sparkles::sparql::results::{self, SolutionsFormat};
use sparkles::sparql::{QueryKind, QueryOptions};
use sparkles::store::{Store, StoreOptions};
use std::io::Write;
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
    #[arg(long)]
    pub query: Option<PathBuf>,
    /// Output format: text, json, xml, csv, tsv, sparkles (graphs: ttl, nt, nq, trig, jsonld,
    /// rdfxml, trix, rt, rpb, rj)
    #[arg(long, default_value = "text")]
    pub results: String,
    /// Engine execution mode (streaming text output uses TSV). Without it, a local
    /// query runs in `auto` mode, except for `text` output, whose table needs every row
    /// first, and a remote query runs in the server's default mode
    #[arg(long, value_parser = ["eager", "streaming", "auto"])]
    pub execution: Option<String>,
    /// Print the query plan instead of executing
    #[arg(long)]
    pub explain: bool,
    /// Follow the query on --server as a live query: print the result, then the rows
    /// each commit adds (+) and removes (-), or JSON lines with --results json
    #[arg(long, conflicts_with_all = ["explain", "at"])]
    pub live: bool,
    /// Print the executed plan and timing after the results
    #[arg(long)]
    pub time: bool,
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
    } = args;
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
    let read_query = || match (query, text) {
        (Some(f), _) => Ok(std::fs::read_to_string(f)?),
        (None, Some(t)) => Ok(t),
        _ => bail!("no query given"),
    };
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
        aggregate_errors: match aggregate_errors {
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
        let mut cursor =
            sparkles::sparql::query_execution(snap.clone(), &q, &qopts, &Default::default(), mode)?;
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
                                results::write_graph(result, format, &store.prefixes(), &mut out)?;
                            } else {
                                let format = http::jena_formats::JenaFormat::from_name(&fmt)
                                    .context("unknown RDF format")?;
                                results::write_jena_graph(result, format, &mut out)?;
                            }
                        }
                    }
                }
                QueryExecution::Select(c) => {
                    let format =
                        SolutionsFormat::from_name(if fmt == "text" { "tsv" } else { &fmt })
                            .context("unknown result format")?;
                    results::write_cursor_solutions(c, format, &mut out, None)?;
                }
                QueryExecution::Ask(result) => {
                    let format =
                        SolutionsFormat::from_name(if fmt == "text" { "tsv" } else { &fmt })
                            .context("unknown result format")?;
                    results::write_solutions(result.result(), format, &mut out, None)?;
                }
                QueryExecution::Graph(c)
                    if fmt == "sparkles" || fmt == SolutionsFormat::Sparkles.media_type() =>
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
        QueryKind::Select | QueryKind::Ask if fmt == "text" => print_table(&r, store, &mut out)?,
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
