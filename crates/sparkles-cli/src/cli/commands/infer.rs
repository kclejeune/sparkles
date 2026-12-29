//! `sparkles infer`: materialize inferences, check consistency diagnostics, explain
//! derivations (`--why` / `--why-not`), and compare entailment diffs (`--diff`).

#[cfg(feature = "reasoning")]
use super::branch;
#[cfg(feature = "reasoning")]
use crate::cli::common::{no_limit_if_zero, open_for_write, validation_note, validation_timeout};
#[cfg(feature = "reasoning")]
use crate::cli::progress::Bar;
use crate::cli::progress::QuietArg;
#[cfg(feature = "reasoning")]
use crate::reasoning;
use crate::{outbound, state};
#[cfg(feature = "reasoning")]
use anyhow::Context;
use anyhow::{Result, bail};
use clap::Subcommand;
#[cfg(feature = "reasoning")]
use sparkles::sparql::QueryOptions;
#[cfg(feature = "reasoning")]
use sparkles::store::Store;
use sparkles::store::StoreOptions;
use std::path::PathBuf;
#[cfg(feature = "reasoning")]
use std::time::Duration;

#[derive(clap::Args)]
pub struct InferCommandArgs {
    #[command(subcommand)]
    pub cmd: Option<InferCmd>,
    #[command(flatten)]
    pub args: Box<InferArgs>,
    #[command(flatten)]
    pub remote: RemotePreviewArgs,
}

/// The server that `infer --dry-run` previews on. `sparkles reason` shares the other
/// options and has its own `--server`, so these are apart from [`InferRunArgs`].
#[derive(clap::Args, Default)]
pub struct RemotePreviewArgs {
    /// A server to preview the run on instead of a local database (with --dataset and
    /// --dry-run)
    #[arg(long, requires = "dataset", conflicts_with = "loc")]
    pub server: Option<String>,
    /// The dataset on --server
    #[arg(long, requires = "server")]
    pub dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long, requires = "server")]
    pub insecure_http: bool,
}

#[derive(Subcommand)]
pub enum InferCmd {
    /// Materialize inferences, optionally checking for inconsistencies afterward
    Run {
        #[command(flatten)]
        run: Box<InferRunArgs>,
        #[command(flatten)]
        remote: RemotePreviewArgs,
    },
    /// Compute derived counts or stream derived N-Triples without writing to the database
    Export(Box<InferExportArgs>),
}

#[derive(clap::Args)]
pub struct InferExportArgs {
    #[arg(long, required = true)]
    pub loc: PathBuf,
    /// rdfs (the default), rdfs-simple, owl-rl, or auto
    #[arg(long)]
    pub profile: Option<String>,
    #[arg(long)]
    pub rules: Option<PathBuf>,
    /// Add a built-in vocabulary's axioms to the rules: geosparql (repeatable)
    #[arg(long = "vocab", value_name = "NAME")]
    pub vocab: Vec<String>,
    /// Also include geo:hasDefaultGeometry for features with exactly one
    /// geo:hasGeometry
    #[arg(long)]
    pub geo_default_geometry: bool,
    /// A graph whose triples the rules read: `default` or a graph IRI (repeatable;
    /// default: the default graph). Without input options, a run reads the graphs
    /// the recorded status names
    #[arg(long = "data-graph", value_name = "GRAPH")]
    pub data_graphs: Vec<String>,
    /// A graph that holds the ontology, read like the data graphs (repeatable)
    #[arg(long = "ontology-graph", value_name = "GRAPH")]
    pub ontology_graphs: Vec<String>,
    /// What to do with owl:imports: `none` or `dataset` (follow them to graphs of the
    /// database, the default)
    #[arg(long, value_name = "MODE")]
    pub imports: Option<String>,
    /// A Jena location-mapping file (lm:name/lm:altName, lm:prefix/lm:altPrefix) for
    /// the imports
    #[arg(long, value_name = "FILE")]
    pub location_mapping: Option<PathBuf>,
    /// Threads that the run evaluates rules on (default: all cores)
    #[arg(long, value_name = "N")]
    pub threads: Option<usize>,
    /// The derived triples the run may produce before it fails (0: no limit)
    #[arg(long, value_name = "N", default_value_t = state::DEFAULT_REASON_MAX_INFERRED)]
    pub max_inferred: usize,
    /// text or json (for --count-only)
    #[arg(long, default_value = "text")]
    pub format: String,
    /// Run full saturation and report the exact derived triple count without expanding
    /// quadratic equivalence cliques or writing to the database
    #[arg(long, conflicts_with = "output", required_unless_present = "output")]
    pub count_only: bool,
    /// Stream derived N-Triples to FILE or `-` for stdout without writing to the
    /// database. Regular files are written atomically via a sibling temporary file and
    /// renamed; non-regular paths such as FIFOs, `/dev/null`, and devices are streamed
    /// directly
    #[arg(
        long,
        value_name = "FILE|-",
        conflicts_with = "count_only",
        required_unless_present = "count_only"
    )]
    pub output: Option<PathBuf>,
    #[command(flatten)]
    pub quiet: QuietArg,
}

#[derive(clap::Args)]
pub struct InferArgs {
    #[command(flatten)]
    pub run: InferRunArgs,
    /// Remove materialized inferences instead
    #[arg(long, conflicts_with_all = ["full", "check"])]
    pub clear: bool,
    /// Print the reasoning status (are the inferences up to date?)
    #[arg(long, conflicts_with_all = ["clear", "check", "profile", "rules"])]
    pub status: bool,
    /// Compare entailments of two states, such as main..feature, without writing
    #[arg(long, value_name = "FROM..TO", conflicts_with_all = ["clear", "full", "status", "check", "why", "why_not"])]
    pub diff: Option<String>,
    /// Set the dataset's query-time reasoning default (spec F17 §2.2): auto, demand,
    /// materialized or false. Alone, it materializes nothing
    #[arg(long, value_name = "MODE", conflicts_with_all = ["clear", "status", "diff"])]
    pub query_default: Option<String>,
    /// With --query-default: record --profile or --rules and the input graph options
    /// as the dataset's query-time reasoning and materialize nothing, as a Jena rule
    /// set in backward mode answers every query on demand (spec F17 §5.3)
    #[arg(long, requires = "query_default", conflicts_with = "check")]
    pub query_only: bool,
    /// Explain why the database entails a triple, given in Turtle with the
    /// database's prefixes, such as '<http://ex.org/tom> a ex:Animal'
    #[arg(long, value_name = "TRIPLE", conflicts_with_all = ["clear", "check", "status", "rules", "full", "why_not"])]
    pub why: Option<String>,
    /// Explain which missing facts would entail a triple
    #[arg(long, value_name = "TRIPLE", conflicts_with_all = ["clear", "check", "status", "rules", "full", "why"])]
    pub why_not: Option<String>,
    /// Missing facts per hypothesis, at most four
    #[arg(long, default_value_t = 2)]
    pub max_missing: usize,
    /// Hypotheses returned by a why-not search
    #[arg(long, default_value_t = 10)]
    pub max_hypotheses: usize,
    /// Read materialized inferences or derive on demand
    #[arg(long, value_parser = ["materialized", "demand"])]
    pub source: Option<String>,
    /// Derivations whose top rules differ, with --why (at most 10)
    #[arg(long, value_name = "N", default_value_t = 1)]
    pub max_trees: usize,
    /// The depth of the trees, with --why (at most 64); deeper nodes are cut
    #[arg(long, value_name = "N", default_value_t = 32)]
    pub max_depth: u32,
    /// With --why or --why-not, print the indented listing of earlier releases, one fact
    /// per line, in place of the proof tree
    #[arg(long)]
    pub raw: bool,
    /// Run full saturation and report the exact derived triple count without expanding
    /// quadratic equivalence cliques or writing to the database
    #[arg(
        long,
        conflicts_with_all = [
            "clear",
            "status",
            "diff",
            "query_default",
            "why",
            "why_not",
            "check",
            "full",
            "refresh_imports",
            "export",
        ]
    )]
    pub count_only: bool,
    /// Stream derived N-Triples to FILE or `-` for stdout without writing to the
    /// database. Regular files are written atomically via a sibling temporary file and
    /// renamed; non-regular paths such as FIFOs, `/dev/null`, and devices are streamed
    /// directly
    #[arg(
        long,
        visible_alias = "output",
        value_name = "FILE|-",
        conflicts_with_all = [
            "clear",
            "status",
            "diff",
            "query_default",
            "why",
            "why_not",
            "check",
            "full",
            "refresh_imports",
            "count_only",
        ]
    )]
    pub export: Option<PathBuf>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum StorageArg {
    Graph,
    Layer,
}

#[derive(clap::Args)]
pub struct InferRunArgs {
    /// Preview the inferred graph change without publishing data or reasoning settings
    #[arg(long)]
    pub dry_run: bool,
    /// Keep derived facts in the stored graph or a disposable layer
    #[arg(long, value_enum)]
    pub storage: Option<StorageArg>,
    // Stays required, as in the v1 command line. Clap waives a required option when one
    // that conflicts with it is given, so `--server` takes its place.
    #[arg(long, required = true)]
    pub loc: Option<PathBuf>,
    /// rdfs (the default), rdfs-simple, owl-rl, or auto
    #[arg(long)]
    pub profile: Option<String>,
    #[arg(long)]
    pub rules: Option<PathBuf>,
    /// Add a built-in vocabulary's axioms to the rules: geosparql (repeatable)
    #[arg(long = "vocab", value_name = "NAME")]
    pub vocab: Vec<String>,
    /// Also materialize geo:hasDefaultGeometry for features with exactly one
    /// geo:hasGeometry
    #[arg(long)]
    pub geo_default_geometry: bool,
    /// Materialize in full instead of updating the previous materialization
    /// incrementally
    #[arg(long)]
    pub full: bool,
    /// Run the inconsistency checks. With infer run, check after materializing.
    /// Exits with 1 when violations are found, 2 when incomplete
    #[arg(long)]
    pub check: bool,
    /// Include the first minimal asserted support of each diagnostics finding
    #[arg(long, requires = "check")]
    pub justify: bool,
    /// Oracle checks shared by all justification searches
    #[arg(long, default_value_t = 500)]
    pub max_checks: usize,
    /// Comma-separated check ids (default: all)
    #[arg(long, value_delimiter = ',', requires = "check")]
    pub checks: Vec<String>,
    /// Findings per check
    #[arg(long, default_value_t = 100, requires = "check")]
    pub limit: usize,
    /// Check the asserted data only, without the materialized inferences
    #[arg(long, requires = "check")]
    pub no_inferences: bool,
    /// Check the merge of these graphs instead of the default graph: `default` or a
    /// graph IRI (repeatable). The inferences are included only with `default`
    #[arg(long = "graph", value_name = "GRAPH", requires = "check")]
    pub graphs: Vec<String>,
    /// `subclass` (type tests follow rdfs:subClassOf*) or `none`
    #[arg(long, default_value = "subclass", requires = "check")]
    pub closure: String,
    /// text, json or mermaid (with --check also turtle)
    #[arg(long, default_value = "text")]
    pub format: String,
    /// Timeout in seconds for diagnostics or explanations
    #[arg(long)]
    pub timeout: Option<f64>,
    /// A graph whose triples the rules read: `default` or a graph IRI (repeatable;
    /// default: the default graph). Without input options, a run reads the graphs
    /// the recorded status names
    #[arg(long = "data-graph", value_name = "GRAPH")]
    pub data_graphs: Vec<String>,
    /// A graph that holds the ontology, read like the data graphs (repeatable)
    #[arg(long = "ontology-graph", value_name = "GRAPH")]
    pub ontology_graphs: Vec<String>,
    /// What to do with owl:imports: `none`, `dataset` (follow them to graphs of the
    /// database, the default) or `fetch` (also load the missing ones, as LOAD does)
    #[arg(long, value_name = "MODE")]
    pub imports: Option<String>,
    /// A Jena location-mapping file (lm:name/lm:altName, lm:prefix/lm:altPrefix) for
    /// the imports
    #[arg(long, value_name = "FILE")]
    pub location_mapping: Option<PathBuf>,
    /// Read Jena ontology document policy RDF, including import mappings and processImports
    #[arg(long, value_name = "FILE")]
    pub ont_policy: Option<PathBuf>,
    /// Load again the imports that earlier runs fetched
    #[arg(long)]
    pub refresh_imports: bool,
    /// Threads that the run evaluates rules on (default: all cores)
    #[arg(long, value_name = "N")]
    pub threads: Option<usize>,
    /// The derived triples the run may produce before it fails (0: no limit; default:
    /// 50000000, or the server's own limit with --server)
    #[arg(long, value_name = "N")]
    pub max_inferred: Option<usize>,
    #[command(flatten)]
    pub quiet: QuietArg,
    // where fetched imports may come from
    #[command(flatten)]
    pub outbound: outbound::OutboundArgs,
}

#[cfg(not(feature = "reasoning"))]
pub fn run(_args: InferCommandArgs, _opts: StoreOptions, _no_validate: bool) -> Result<()> {
    bail!("built without the `reasoning` feature")
}

#[cfg(feature = "reasoning")]
pub fn run(cmd_args: InferCommandArgs, opts: StoreOptions, no_validate: bool) -> Result<()> {
    let InferCommandArgs { cmd, args, remote } = cmd_args;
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
        raw,
        count_only,
        export,
    } = *args;
    if let Some(InferCmd::Export(export_args)) = cmd {
        return self::export(*export_args, opts);
    }
    let (explicit_run, run, remote) = match cmd {
        Some(InferCmd::Run { run, remote }) => (true, *run, remote),
        Some(InferCmd::Export(_)) => unreachable!("handled above"),
        None => (false, run, remote),
    };
    let RemotePreviewArgs {
        server,
        dataset,
        insecure_http,
    } = remote;
    let InferRunArgs {
        dry_run,
        storage,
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
        ont_policy,
        refresh_imports,
        threads,
        max_inferred,
        quiet,
        outbound,
    } = run;
    if ont_policy.is_some()
        && (count_only
            || export.is_some()
            || diff.is_some()
            || why.is_some()
            || why_not.is_some()
            || status
            || clear)
    {
        bail!("--ont-policy applies to a materialization or --query-only");
    }
    if dry_run
        && (clear
            || status
            || diff.is_some()
            || query_default.is_some()
            || query_only
            || why.is_some()
            || why_not.is_some()
            || count_only
            || export.is_some()
            || check)
    {
        bail!("--dry-run applies to inference materialization only");
    }
    if raw && why.is_none() && why_not.is_none() {
        bail!("--raw applies to --why and --why-not");
    }
    if why.is_some() || why_not.is_some() {
        let mode = if why_not.is_some() { "whyNot" } else { "why" };
        let text = why.or(why_not).expect("explanation text");
        return explain_cli(
            loc.as_deref(),
            server.as_deref(),
            dataset.as_deref(),
            insecure_http,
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
            raw,
        );
    }
    if let Some(server) = server {
        let ds = crate::cli::common::remote_dataset("infer", Some(&server), dataset.as_deref())?;
        if !sparkles::catalog::valid_name(ds.split('@').next().unwrap()) {
            bail!("invalid dataset name");
        }
        if status || clear || check || diff.is_some() {
            let mut query = Vec::new();
            let (method, suffix) = if status {
                ("GET", "")
            } else if clear {
                ("DELETE", "")
            } else if check {
                if !checks.is_empty() {
                    query.push(("checks".into(), checks.join(",")));
                }
                query.push(("limit".into(), limit.to_string()));
                query.extend(graphs.into_iter().map(|graph| ("graph".into(), graph)));
                query.push(("closure".into(), closure));
                if no_inferences {
                    query.push(("reasoning".into(), "false".into()));
                }
                query.push(("justify".into(), justify.to_string()));
                query.push(("maxChecks".into(), max_checks.to_string()));
                ("GET", "/diagnostics")
            } else {
                let (from, to) = diff
                    .as_deref()
                    .and_then(|v| v.split_once(".."))
                    .context("expected FROM..TO")?;
                query.extend([("from".into(), from.into()), ("to".into(), to.into())]);
                if let Some(p) = profile {
                    query.push(("profile".into(), p));
                }
                ("GET", "/diff")
            };
            if let Some(t) = timeout {
                query.push(("timeout".into(), t.to_string()));
            }
            let q = crate::cli::common::encode_query_pairs(&query);
            let value = crate::cli::common::remote_dataset_json(
                Some(&server),
                Some(&ds),
                insecure_http,
                method,
                |ds| format!("/api/v1/datasets/{ds}/reasoning{suffix}?{q}"),
                None,
            )?;
            if check && format == "mermaid" {
                print!(
                    "{}",
                    crate::cli::proof_tree::ProofTree::new([]).justifications_mermaid(&value)
                );
            } else {
                crate::cli::report::line(&mut std::io::stdout().lock(), &value)?;
            }
            if check {
                std::process::exit(match value["status"].as_str() {
                    _ if value["justificationsComplete"] == false => 2,
                    Some("none-found") => 0,
                    Some("violations-found") => 1,
                    Some("incomplete") => 2,
                    _ => bail!("missing or invalid diagnostics status"),
                });
            }
            return Ok(());
        }

        if no_validate {
            bail!("--no-validate requires --loc");
        }
        if matches!(storage, Some(StorageArg::Layer)) {
            bail!("--dry-run requires graph storage");
        }
        if refresh_imports || imports.as_deref() == Some("fetch") {
            bail!("--dry-run cannot fetch or refresh imports");
        }
        let inputs = cli_inputs(
            &data_graphs,
            &ontology_graphs,
            imports.as_deref(),
            location_mapping.as_deref(),
            ont_policy.as_deref(),
        )?;
        let request = remote_request(
            profile,
            rules.as_deref(),
            vocab,
            geo_default_geometry,
            full,
            inputs,
            threads,
            max_inferred,
        )?;
        if !dry_run {
            let value = crate::cli::common::remote_dataset_json(
                Some(&server),
                Some(&ds),
                insecure_http,
                "POST",
                |ds| format!("/api/v1/datasets/{ds}/reasoning"),
                Some(&request),
            )?;
            return crate::cli::report::line(&mut std::io::stdout().lock(), &value);
        }
        #[cfg(feature = "auth")]
        return super::update::print_preview(
            "graph reason run",
            &mut crate::remote::client::preview_reasoning(&server, insecure_http, &ds, &request)?,
        );
        #[cfg(not(feature = "auth"))]
        {
            let _ = request;
            return crate::cli::common::no_remote(&ds, insecure_http);
        }
    }
    let loc = loc.context("--loc is required")?;
    let max_inferred = max_inferred.unwrap_or(state::DEFAULT_REASON_MAX_INFERRED);
    if count_only || export.is_some() {
        return self::export(
            InferExportArgs {
                loc,
                profile,
                rules,
                vocab,
                geo_default_geometry,
                data_graphs,
                ontology_graphs,
                imports,
                location_mapping,
                threads,
                max_inferred,
                format,
                count_only,
                output: export,
                quiet,
            },
            opts,
        );
    }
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
    // bad check options exit with 2, before any work
    let closure = match Closure::parse(&closure) {
        Some(c) => c,
        None => crate::cli::report::invalid(format_args!(
            "{}",
            format_unknown_closure(&closure, crate::cli::report::structured())
        )),
    };
    if let Err(bad) = diagnostics::select_checks(&checks) {
        crate::cli::report::invalid(format_args!(
            "{}",
            format_unknown_diagnostics_check(&bad, crate::cli::report::structured())
        ))
    }
    let graphs = match diagnostics::parse_graphs(&graphs) {
        Ok(g) => g,
        Err(bad) => crate::cli::report::invalid(format_args!(
            "{}",
            format_invalid_diagnostics_graph(&bad, crate::cli::report::structured())
        )),
    };
    let extras = sparkles_reasoner::Extras::parse(&vocab, geo_default_geometry)?;
    extras.validate()?;
    if check && !(1..=diagnostics::MAX_LIMIT).contains(&limit) {
        crate::cli::report::invalid(format_args!(
            "error: --limit must be between 1 and {}",
            diagnostics::MAX_LIMIT
        ))
    }
    let diagnostic_timeout = if check {
        validation_timeout(timeout)
    } else {
        None
    };
    if !loc.join("CURRENT").exists() {
        bail!("{} is not a Sparkles database (no CURRENT)", loc.display());
    }
    let store = open_for_write(&loc, opts, no_validate, false)?;
    if let Some(mode) = &query_default {
        use sparkles::reasoning::setting;
        let mut s = setting::try_read(&loc)?.unwrap_or_default();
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
                    p.parse::<sparkles_reasoner::ProfileRequest>(),
                    Ok(sparkles_reasoner::ProfileRequest::Explicit(
                        sparkles_reasoner::Profile::ShaclAf(_)
                    ))
                ) {
                    crate::cli::report::invalid(format_args!(
                        "error: --query-only cannot take the shacl-af profile, whose \
                         rules run only in a materialization"
                    ))
                }
                s.profile = Some(p.clone());
                s.requested_profile = p.trim().eq_ignore_ascii_case("auto").then(|| "auto".into());
                s.rules = None;
            }
            // a fetch loads graphs into the store and records them with a
            // materialization, which a query-only setting does not have
            if refresh_imports || imports.as_deref() == Some("fetch") {
                crate::cli::report::invalid(format_args!(
                    "error: --query-only takes --imports none or dataset, and no \
                     --refresh-imports; fetch the imports with a materialization"
                ))
            }
            if let Some(i) = cli_inputs(
                &data_graphs,
                &ontology_graphs,
                imports.as_deref(),
                location_mapping.as_deref(),
                ont_policy.as_deref(),
            )? {
                i.validate()?;
                s.inputs = Some(serde_json::to_value(&i)?);
            }
        }
        s.validate()?;
        setting::write(&loc, Some(&s))?;
        progress_note!("query-time reasoning default set to {mode}");
        if query_only || (profile.is_none() && rules.is_none() && !check && extras.is_empty()) {
            return Ok(());
        }
    }
    if status {
        return print_reasoning_status(&loc, &store, &format);
    }
    if clear {
        let n = sparkles_reasoner::clear(&store)?;
        state::write_reasoning_file(&loc, None)?;
        progress_note!("removed {n} inferred triples");
        return Ok(());
    }
    if explicit_run || !check || profile.is_some() || rules.is_some() || !extras.is_empty() {
        // the previous materialization, updated incrementally when it can be
        let previous = state::read_reasoning_file(&loc);
        let bare_rerun = profile.is_none() && rules.is_none();
        let profile_request: sparkles_reasoner::ProfileRequest = match rules {
            Some(f) => sparkles_reasoner::ProfileRequest::Explicit(
                sparkles_reasoner::Profile::Rules(std::fs::read_to_string(f)?),
            ),
            None => match profile.as_deref() {
                Some(p) => p
                    .parse()
                    .map_err(|_| anyhow::anyhow!("unknown profile '{p}'"))?,
                None => match previous.as_ref().and_then(|r| r.profile_request().ok()) {
                    Some(sparkles_reasoner::ProfileRequest::Auto) => {
                        sparkles_reasoner::ProfileRequest::Auto
                    }
                    _ => sparkles_reasoner::ProfileRequest::Explicit(
                        sparkles_reasoner::Profile::Rdfs,
                    ),
                },
            },
        };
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
            ont_policy.as_deref(),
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
            if dry_run {
                bail!("--dry-run cannot fetch or refresh imports");
            }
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
                progress_note!("fetched owl:imports <{i}>");
            }
            for w in &f.warnings {
                progress_note!("warning: {w}");
            }
            fetched.extend(f.fetched);
        }
        // the input graphs' axioms outside OWL 2 RL, in the state the run reads
        // (spec F21 §7); for `auto`, the router computes outside-RL diagnostics directly
        // under the writer lock
        #[cfg(not(feature = "ontology"))]
        let inspect: Option<sparkles_reasoner::InspectFn> = None;
        #[cfg(feature = "ontology")]
        let inspect = matches!(
            profile_request,
            sparkles_reasoner::ProfileRequest::Explicit(sparkles_reasoner::Profile::OwlRl)
        )
        .then(|| sparkles::handles::ontology::rl_inspector(&store, &inputs, Default::default()));
        let promotion_ceiling = if bare_rerun && profile_request.is_auto() {
            match previous.as_ref() {
                Some(p) => p.parsed_promotion_ceiling()?,
                None => None,
            }
        } else {
            None
        };
        let storage = match storage {
            Some(StorageArg::Layer) => sparkles_reasoner::Storage::Layer,
            None if bare_rerun => previous
                .as_ref()
                .map(|p| p.storage_mode())
                .transpose()?
                .unwrap_or_default(),
            _ => sparkles_reasoner::Storage::Graph,
        };
        if dry_run && storage == sparkles_reasoner::Storage::Layer {
            bail!("--dry-run requires graph storage");
        }
        let bar = Bar::new(quiet.quiet);
        let result = sparkles_reasoner::materialize_request_incremental(
            &store,
            &profile_request,
            &extras,
            sparkles_reasoner::Incremental { since, cache: None },
            &sparkles_reasoner::ReasonOptions {
                dry_run,
                storage,
                inputs: inputs.clone(),
                threads,
                max_inferred: no_limit_if_zero(max_inferred),
                inspect,
                promotion_ceiling: promotion_ceiling.clone(),
                progress: bar.progress().as_fn(),
                ..Default::default()
            },
        );
        if result.is_ok() {
            bar.finish();
        }
        drop(bar);
        if dry_run {
            let report = match result {
                // Incremental inference can finish without opening a write.
                Ok(_) => store
                    .write_as(sparkles::commit::CommitKind::Reason)
                    .preview(Default::default())?,
                Err(error) => {
                    sparkles::preview::catch::<()>(Err(error.downcast::<sparkles::Error>()?))?
                }
            };
            return super::update::local_preview("graph reason run", &loc, &store, &report);
        }
        let r = result?;
        // lets `sparkles serve` pick the inferences up for this database, with
        // the database's automatic re-run setting kept
        let mut info = reasoning::recorded_request(
            &profile_request,
            promotion_ceiling.as_ref(),
            &extras,
            &r,
            &store,
        );
        info.set_modes(storage);
        reasoning::record_inputs(&mut info, &inputs, &r, fetched);
        info.auto = previous.and_then(|i| i.auto);
        state::write_reasoning_file(&loc, Some(&info))?;
        let route_note = if profile_request.is_auto() {
            format!(" [auto -> {}]", r.profile)
        } else {
            String::new()
        };
        progress_note!(
            "{} inferred triples{route_note} ({} rules, {} ms; {}) → graph <{}>{}",
            r.inferred,
            r.rules,
            r.millis,
            reasoning::run_text(&r),
            sparkles_reasoner::INFERRED_GRAPH,
            validation_note(r.receipt.as_ref().and_then(|r| r.validation.as_deref()))
        );
        for w in r.warnings {
            progress_note!("warning: {w}");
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
    let (report, j, supports) = match evaluate_local_diagnostics(
        &name,
        &diagnostic_dataset,
        info.as_ref(),
        &dopts,
        justify,
        max_checks,
    ) {
        Ok(r) => r,
        Err(LocalDiagnosticsError::Invalid(e)) => crate::cli::report::invalid(format_args!(
            "{}",
            format_cli_error(&format!("{e:#}"), crate::cli::report::structured())
        )),
        Err(LocalDiagnosticsError::Other(e)) => return Err(e),
    };
    if format == "json" {
        println!("{}", serde_json::to_string_pretty(&j)?);
    } else if format == "mermaid" {
        print!("{}", diagnostics_mermaid(&dopts.prefixes, &j));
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
            print!(
                "{}",
                crate::cli::proof_tree::ProofTree::render_with_style(
                    dopts.prefixes.iter().cloned(),
                    crate::cli::style::Style::stdout(),
                )
                .justifications(&supports.supports.to_json())
            );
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

/// The body of `POST /api/v1/datasets/{ds}/reasoning` for the options of a remote preview. An option that
/// was not given is left out, so that the server's own default applies.
#[cfg(feature = "reasoning")]
#[allow(clippy::too_many_arguments)]
fn remote_request(
    profile: Option<String>,
    rules: Option<&std::path::Path>,
    vocab: Vec<String>,
    geo_default_geometry: bool,
    full: bool,
    inputs: Option<sparkles_reasoner::Inputs>,
    threads: Option<usize>,
    max_inferred: Option<usize>,
) -> Result<serde_json::Value> {
    let mut request = match inputs {
        Some(inputs) => {
            inputs.validate()?;
            serde_json::to_value(&inputs)?
        }
        None => serde_json::json!({}),
    };
    if let Some(file) = rules {
        request["profile"] = "rules".into();
        request["rules"] = std::fs::read_to_string(file)
            .with_context(|| format!("reading {}", file.display()))?
            .into();
    } else if let Some(profile) = profile {
        request["profile"] = profile.into();
    }
    if !vocab.is_empty() {
        request["vocabularies"] = vocab.into();
    }
    if geo_default_geometry {
        request["geoDefaultGeometry"] = true.into();
    }
    if full {
        request["full"] = true.into();
    }
    if let Some(threads) = threads {
        request["threads"] = threads.into();
    }
    // a limit that was given is sent even when it is the default of a local run, since
    // the server's own may be higher
    if let Some(limit) = max_inferred {
        if limit == 0 {
            bail!("--max-inferred 0 removes the limit of a local run only");
        }
        request["maxInferred"] = limit.into();
    }
    Ok(request)
}

/// The input graphs that `sparkles infer` was given, or `None` when it was given none of
/// the input options and the recorded inputs apply.
#[cfg(feature = "reasoning")]
fn cli_inputs(
    data_graphs: &[String],
    ontology_graphs: &[String],
    imports: Option<&str>,
    location_mapping: Option<&std::path::Path>,
    ont_policy: Option<&std::path::Path>,
) -> Result<Option<sparkles_reasoner::Inputs>> {
    if data_graphs.is_empty()
        && ontology_graphs.is_empty()
        && imports.is_none()
        && location_mapping.is_none()
        && ont_policy.is_none()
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
    if let Some(file) = ont_policy {
        let (format, _) =
            sparkles::io::format_for_path(file).context("unknown ontology policy format")?;
        i.apply_ont_policy(&std::fs::read(file)?, format)?;
    }
    Ok(Some(i))
}

/// `sparkles infer --why`: the proof trees of a triple, as text or JSON. Exits with
/// 1 when no derivation is found and 2 when the search passes its limits.
#[cfg(feature = "reasoning")]
#[allow(clippy::too_many_arguments)]
fn explain_cli(
    loc: Option<&std::path::Path>,
    server: Option<&str>,
    dataset: Option<&str>,
    insecure_http: bool,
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
    raw: bool,
) -> Result<()> {
    use crate::cli::common::remote_refusal;
    use crate::cli::proof_tree::{ProofTree, check_answer, triple_json};
    use crate::cli::style::Style;
    use sparkles::reasoning::explain as ex;
    if !matches!(format, "text" | "json" | "mermaid") {
        crate::cli::report::invalid(format_args!(
            "{}",
            format_unknown_explain_format(format, crate::cli::report::structured())
        ))
    }
    if raw && format != "text" {
        crate::cli::report::invalid(format_args!(
            "{}",
            format_raw_format_conflict(format, crate::cli::report::structured())
        ))
    }
    if !(1..=ex::MAX_TREES).contains(&max_trees) {
        crate::cli::report::invalid(format_args!(
            "error: --max-trees must be between 1 and {}",
            ex::MAX_TREES
        ))
    }
    if !(1..=ex::MAX_DEPTH).contains(&max_depth) {
        crate::cli::report::invalid(format_args!(
            "error: --max-depth must be between 1 and {}",
            ex::MAX_DEPTH
        ))
    }
    let ds = if server.is_none() {
        let loc = loc.context("--store is required")?;
        crate::cli::common::require_database(loc)?;
        Some(sparkles::Dataset::open(loc)?)
    } else {
        None
    };
    let prefixes: Vec<(String, String)> = ds
        .as_ref()
        .map(|d| d.prefixes().into_iter().collect())
        .unwrap_or_default();
    let triple = ex::triple_from_text(text, &prefixes)?;
    let asked = triple_json(&triple);
    let request = serde_json::json!({"triple":asked,
        "mode":mode,"source":source,"profile":profile,"maxTrees":max_trees,"maxDepth":max_depth,
        "maxMissing":max_missing,"maxHypotheses":max_hypotheses});
    let (mut req, _, _) = ex::request_from_json(&request)?;
    req.timeout = match timeout {
        None => None,
        Some(t) => match Duration::try_from_secs_f64(t) {
            Ok(d) if t > 0.0 => Some(d),
            _ => crate::cli::report::invalid(format_args!(
                "error: --timeout must be a positive number of seconds"
            )),
        },
    };
    let Some(ds) = ds else {
        let name = dataset.context("--dataset is required")?;
        if !sparkles::catalog::valid_name(name) {
            bail!("invalid dataset name");
        }
        let mut body = request;
        if let Some(t) = timeout {
            body["timeout"] = t.into();
        }
        body.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        let value = crate::cli::common::remote_dataset_json(
            server,
            Some(name),
            insecure_http,
            "POST",
            |ds| format!("/api/v1/datasets/{ds}/reasoning/explain"),
            Some(&body),
        );
        let value = match value {
            Ok(value) => {
                check_answer(mode, &value).context("the server's answer is no explanation")?;
                value
            }
            // two refusals are answers, and any other 404 is a missing dataset
            Err(e) => {
                if let Some(message) = remote_refusal(&e, 422, ex::REASONING_BUDGET) {
                    crate::cli::report::invalid(format_args!(
                        "{}",
                        format_cli_error(&message, crate::cli::report::structured())
                    ))
                }
                if mode != "why" || remote_refusal(&e, 404, ex::NO_VISIBLE_DERIVATION).is_none() {
                    return Err(e);
                }
                serde_json::json!({"mode":"why","entailed":false})
            }
        };
        if raw || format == "json" {
            crate::cli::report::line(&mut std::io::stdout().lock(), &value)?;
        } else if format == "mermaid" {
            print!(
                "{}",
                ProofTree::new(prefixes).explanation_mermaid(&asked, &value)
            );
        } else {
            print!(
                "{}",
                ProofTree::render_with_style(prefixes, Style::stdout()).explanation(&asked, &value)
            );
        }
        if mode == "why" && value["entailed"] == false {
            std::process::exit(1)
        }
        return Ok(());
    };
    let e = match ds.reasoning().explain(&req) {
        Ok(e) => e,
        Err(sparkles::Error::Component(c)) if c.code == ex::REASONING_BUDGET => {
            crate::cli::report::invalid(format_args!(
                "{}",
                format_cli_error(&c.message, crate::cli::report::structured())
            ))
        }
        Err(e) => return Err(e.into()),
    };
    let answer = ex::explanation_json(&e);
    let found = answer["entailed"] == true || mode == "whyNot";
    if format == "json" {
        println!("{}", serde_json::to_string_pretty(&answer)?);
    } else if format == "mermaid" {
        print!(
            "{}",
            ProofTree::new(prefixes).explanation_mermaid(&asked, &answer)
        );
    } else if !raw {
        print!(
            "{}",
            ProofTree::render_with_style(prefixes, Style::stdout()).explanation(&asked, &answer)
        );
    } else {
        let proof = ex::explanation_text(&e, &prefixes);
        crate::cli::diagnostic::Diagnostic::new(prefixes).show(
            &mut std::io::stdout().lock(),
            "explanation[reason]",
            text,
            &[("proof", proof)],
        )?;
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
    if let Some(req) = &info.requested_profile {
        println!("requested       {req}");
    }
    if let Some(res) = &info.resolved_profile {
        println!("resolved        {res}");
    }
    if let Some(ver) = info.router_version {
        println!("routerVersion   {ver}");
    }
    if !info.route_reasons.is_empty() {
        println!("routeReasons    {}", info.route_reasons.join(", "));
    }
    if let Some(sc) = info.source_commit {
        println!("sourceCommit    {sc}");
    }
    if let Some(d) = &info.program_digest {
        println!("programDigest   {d}");
    }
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

/// Format an untrusted error message for human terminal output or structured JSON.
///
/// Human output neutralizes ESC, C0/C1 controls, and DEL so remote or data-derived
/// messages cannot inject terminal escape sequences; structured JSON output keeps
/// the original string intact for `serde_json` escaping.
#[cfg(feature = "reasoning")]
fn format_cli_error(message: &str, structured: bool) -> String {
    if structured {
        format!("error: {message}")
    } else {
        format!(
            "error: {}",
            crate::cli::style::sanitize_terminal_text(message)
        )
    }
}

#[cfg(feature = "reasoning")]
enum LocalDiagnosticsError {
    Invalid(anyhow::Error),
    Other(anyhow::Error),
}

#[cfg(feature = "reasoning")]
fn evaluate_local_diagnostics(
    name: &str,
    diagnostic_dataset: &sparkles::Dataset,
    info: Option<&state::ReasoningInfo>,
    dopts: &sparkles_reasoner::diagnostics::DiagnoseOptions,
    justify: bool,
    max_checks: usize,
) -> std::result::Result<
    (
        sparkles_reasoner::diagnostics::DiagnosticsReport,
        serde_json::Value,
        Option<sparkles::reasoning::justify::JustifiedDiagnostics>,
    ),
    LocalDiagnosticsError,
> {
    let supports = if justify {
        Some(
            diagnostic_dataset
                .reasoning()
                .diagnostics_justified(
                    dopts,
                    &sparkles::reasoning::analysis::AnalysisOptions {
                        timeout: dopts.timeout,
                        ..Default::default()
                    },
                    max_checks,
                )
                .map_err(|e| LocalDiagnosticsError::Other(e.into()))?,
        )
    } else {
        None
    };
    let (report, mut j) = supports
        .as_ref()
        .map(|supports| {
            Ok(reasoning::diagnostics_render(
                name,
                supports.diagnostics.clone(),
            ))
        })
        .unwrap_or_else(|| {
            reasoning::diagnostics_json(name, diagnostic_dataset.store(), info, dopts)
        })
        .map_err(LocalDiagnosticsError::Invalid)?;
    if let Some(supports) = &supports {
        supports.attach(&mut j);
    }
    Ok((report, j, supports))
}

#[cfg(feature = "reasoning")]
fn diagnostics_mermaid(prefixes: &[(String, String)], report_json: &serde_json::Value) -> String {
    crate::cli::proof_tree::ProofTree::new(prefixes.iter().cloned())
        .justifications_mermaid(report_json)
}

#[cfg(feature = "reasoning")]
fn format_unknown_closure(closure: &str, structured: bool) -> String {
    if structured {
        format!("error: unknown closure '{closure}' (expected subclass or none)")
    } else {
        format!(
            "error: unknown closure '{}' (expected subclass or none)",
            crate::cli::style::sanitize_inline(closure)
        )
    }
}

#[cfg(feature = "reasoning")]
fn format_unknown_diagnostics_check(check: &str, structured: bool) -> String {
    if structured {
        format!("error: unknown diagnostics check '{check}'")
    } else {
        format!(
            "error: unknown diagnostics check '{}'",
            crate::cli::style::sanitize_inline(check)
        )
    }
}

#[cfg(feature = "reasoning")]
fn format_invalid_diagnostics_graph(graph: &str, structured: bool) -> String {
    if structured {
        format!("error: --graph must be default or an absolute IRI, not '{graph}'")
    } else {
        format!(
            "error: --graph must be default or an absolute IRI, not '{}'",
            crate::cli::style::sanitize_inline(graph)
        )
    }
}

#[cfg(feature = "reasoning")]
fn format_unknown_explain_format(format: &str, structured: bool) -> String {
    if structured {
        format!("error: unknown format '{format}' (expected text, json or mermaid)")
    } else {
        format!(
            "error: unknown format '{}' (expected text, json or mermaid)",
            crate::cli::style::sanitize_inline(format)
        )
    }
}

#[cfg(feature = "reasoning")]
fn format_raw_format_conflict(format: &str, structured: bool) -> String {
    if structured {
        format!("error: --raw and --format {format} cannot be used together")
    } else {
        format!(
            "error: --raw and --format {} cannot be used together",
            crate::cli::style::sanitize_inline(format)
        )
    }
}

/// Text form of a diagnostics report.
#[cfg(feature = "reasoning")]
fn print_diagnostics(r: &sparkles_reasoner::diagnostics::DiagnosticsReport, j: &serde_json::Value) {
    let mut out = std::io::stdout().lock();
    let _ = write_diagnostics(&mut out, r, j);
}

#[cfg(feature = "reasoning")]
fn write_diagnostics(
    out: &mut impl std::io::Write,
    r: &sparkles_reasoner::diagnostics::DiagnosticsReport,
    j: &serde_json::Value,
) -> std::io::Result<()> {
    use crate::cli::style::{sanitize_inline, sanitize_terminal_text};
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
        writeln!(
            out,
            "{:<14} {}{sev}{basis}",
            sanitize_inline(f.rule),
            sanitize_inline(&f.message)
        )?;
    }
    for c in &r.checks {
        let id = sanitize_inline(c.id);
        match c.status {
            CheckStatus::Truncated => writeln!(
                out,
                "{id}: the first {} findings are shown; raise --limit for more",
                c.findings
            )?,
            CheckStatus::Timeout => writeln!(out, "{id}: timed out")?,
            CheckStatus::Error => writeln!(
                out,
                "{id}: error: {}",
                sanitize_terminal_text(c.error.as_deref().unwrap_or_default())
            )?,
            _ => {}
        }
    }
    let inf = &j["scope"]["inferences"];
    let fresh = inf["stale"].as_bool() == Some(false);
    if inf["included"] == true
        && !fresh
        && r.findings.iter().any(|f| f.basis == Basis::UsesInferences)
    {
        writeln!(
            out,
            "note: the inferences are not known to be up to date; findings marked (uses inferences) may be outdated"
        )?;
    }
    if !r.graphs.is_empty() {
        let graphs: Vec<String> = r.graphs.iter().map(|g| sanitize_inline(g)).collect();
        writeln!(out, "checked graphs: {}", graphs.join(", "))?;
    }
    let n = r.findings.len();
    let checks = r.checks.len();
    writeln!(
        out,
        "{}{} ({checks} check{}; this is not a full OWL consistency check)",
        r.status.name(),
        if n > 0 {
            format!(": {n} finding{}", if n == 1 { "" } else { "s" })
        } else {
            String::new()
        },
        if checks == 1 { "" } else { "s" }
    )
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
    let (dataset, _keep_main) = branch::open_db(loc, options)?.into_dataset();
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

#[cfg(feature = "reasoning")]
struct TempFileGuard {
    path: Option<PathBuf>,
}

#[cfg(feature = "reasoning")]
impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

#[cfg(feature = "reasoning")]
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(feature = "reasoning")]
fn create_sibling_temp(target: &std::path::Path) -> Result<(PathBuf, std::fs::File)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".sparkles-infer-export-{pid}-{seq}.tmp"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("creating temporary file {}", tmp.display()));
            }
        }
    }
    bail!(
        "could not allocate temporary export file beside {}",
        target.display()
    )
}

#[cfg(feature = "reasoning")]
fn term_display(t: &oxrdf::Term) -> String {
    match t {
        oxrdf::Term::NamedNode(n) => n.as_str().to_string(),
        other => other.to_string(),
    }
}

/// Read-only `sparkles graph reason export` (and the internal typed `infer export`,
/// `--count-only` and `--export FILE|-` handlers): runs full saturation with compact
/// symmetric+transitive components without writing to the store, reports exact derived
/// counts in `O(N)` RAM, or streams N-Triples directly. Regular file outputs are written
/// atomically via a sibling temporary file and renamed; non-regular paths such as FIFOs,
/// `/dev/null`, and devices are streamed directly.
#[cfg(feature = "reasoning")]
pub(crate) fn export(args: InferExportArgs, opts: StoreOptions) -> Result<()> {
    use std::io::Write;
    use std::time::Instant;

    let t_total = Instant::now();
    let InferExportArgs {
        loc,
        profile,
        rules,
        vocab,
        geo_default_geometry,
        data_graphs,
        ontology_graphs,
        imports,
        location_mapping,
        threads,
        max_inferred,
        format,
        count_only,
        output,
        quiet,
    } = args;

    if !count_only && output.is_none() {
        bail!("either --count-only or --output FILE|- is required");
    }
    if count_only && !matches!(format.as_str(), "text" | "json") {
        bail!("unknown format '{format}' for --count-only (expected text or json)");
    }
    let extras = sparkles_reasoner::Extras::parse(&vocab, geo_default_geometry)?;
    extras.validate()?;
    if !loc.join("CURRENT").exists() {
        bail!("{} is not a Sparkles database (no CURRENT)", loc.display());
    }
    let previous = state::read_reasoning_file(&loc);
    let profile_request: sparkles_reasoner::ProfileRequest = match rules {
        Some(f) => sparkles_reasoner::ProfileRequest::Explicit(sparkles_reasoner::Profile::Rules(
            std::fs::read_to_string(f)?,
        )),
        None => match profile.as_deref() {
            Some(p) => p
                .parse()
                .map_err(|_| anyhow::anyhow!("unknown profile '{p}'"))?,
            None => match previous.as_ref().and_then(|r| r.profile_request().ok()) {
                Some(sparkles_reasoner::ProfileRequest::Auto) => {
                    sparkles_reasoner::ProfileRequest::Auto
                }
                _ => sparkles_reasoner::ProfileRequest::Explicit(sparkles_reasoner::Profile::Rdfs),
            },
        },
    };
    let inputs = match cli_inputs(
        &data_graphs,
        &ontology_graphs,
        imports.as_deref(),
        location_mapping.as_deref(),
        None,
    )? {
        Some(i) => i,
        None => match &previous {
            Some(p) => p.run_inputs()?,
            None => Default::default(),
        },
    };
    inputs.validate()?;
    if inputs.imports == sparkles_reasoner::ImportMode::Fetch {
        bail!("read-only infer export cannot use --imports fetch; use --imports dataset or none");
    }

    let db = branch::open_query_db(&loc, opts)?;
    let snap = db.snapshot();
    let max_inferred_limit = no_limit_if_zero(max_inferred);
    let t_reason = Instant::now();
    let bar = Bar::new(quiet.quiet);
    let closed = sparkles_reasoner::infer_compressed_request_with(
        snap,
        &profile_request,
        &extras,
        &sparkles_reasoner::ReasonOptions {
            inputs,
            threads,
            max_inferred: max_inferred_limit,
            progress: bar.progress().as_fn(),
            ..Default::default()
        },
    )?;
    let reason_ms = t_reason.elapsed().as_millis() as u64;
    let counts = closed.exact_derived_counts()?;
    if counts.raw > max_inferred_limit as u128 {
        return Err(sparkles_reasoner::InferredLimitExceeded {
            limit: max_inferred_limit,
            context: " (exporting derived triples)".into(),
        }
        .into());
    }

    let compact_preds: Vec<String> = closed
        .compact_component_predicates()
        .iter()
        .map(term_display)
        .collect();
    let compact_components = closed.compact_component_count();
    let compact_members = closed.compact_member_count();
    let same_as_classes = closed.equiv_class_count();
    let same_as_members = closed.equiv_member_count();
    let report = closed.report();

    if count_only {
        bar.finish();
        let total_ms = t_total.elapsed().as_millis() as u64;
        if format == "json" {
            let inferred_json = match u64::try_from(counts.valid_rdf) {
                Ok(n) => serde_json::json!(n),
                Err(_) => serde_json::json!(counts.valid_rdf.to_string()),
            };
            let raw_json = match u64::try_from(counts.raw) {
                Ok(n) => serde_json::json!(n),
                Err(_) => serde_json::json!(counts.raw.to_string()),
            };
            let mut j = serde_json::json!({
                "profile": report.profile,
                "inferred": inferred_json,
                "rawInferred": raw_json,
                "canonicalInferred": closed.canonical_derived_len(),
                "rules": report.rules,
                "iterations": report.iterations,
                "reasonMs": reason_ms,
                "totalMs": total_ms,
                "peakBytes": report.peak_bytes,
                "compactPredicates": compact_preds,
                "compactComponents": compact_components,
                "compactMembers": compact_members,
                "sameAsClasses": same_as_classes,
                "sameAsMembers": same_as_members,
            });
            if let Some(req) = &report.requested_profile {
                j["requestedProfile"] = serde_json::json!(req);
            }
            if let Some(res) = &report.resolved_profile {
                j["resolvedProfile"] = serde_json::json!(res);
            }
            if let Some(ver) = report.router_version {
                j["routerVersion"] = serde_json::json!(ver);
            }
            if !report.route_reasons.is_empty() {
                j["routeReasons"] = serde_json::json!(report.route_reasons);
            }
            if let Some(sc) = report.source_commit {
                j["sourceCommit"] = serde_json::json!(sc);
            }
            if let Some(d) = &report.program_digest {
                j["programDigest"] = serde_json::json!(d);
            }
            println!("{}", serde_json::to_string_pretty(&j)?);
        } else {
            println!("inferred            {}", counts.valid_rdf);
            println!("canonical_inferred  {}", closed.canonical_derived_len());
            println!("rules               {}", report.rules);
            println!("iterations          {}", report.iterations);
            println!("reason_ms           {reason_ms}");
            println!("total_ms            {total_ms}");
            println!("peak_bytes          {}", report.peak_bytes);
            if !compact_preds.is_empty() {
                println!("compact_predicates  {}", compact_preds.join(", "));
                println!("compact_components  {compact_components}");
                println!("compact_members     {compact_members}");
            }
            if same_as_classes > 0 {
                println!("same_as_classes     {same_as_classes}");
                println!("same_as_members     {same_as_members}");
            }
        }
        return Ok(());
    }

    let target = output.expect("checked above");
    let emitted = if target.as_os_str() == "-" {
        // the triples may go to the terminal that shows the bar
        bar.finish();
        let stdout = std::io::stdout();
        let mut lock = stdout.lock();
        let n = closed.write_derived_ntriples(&mut lock)?;
        lock.flush()?;
        n
    } else {
        bar.report(0.95, "writing triples");
        let direct_special = match std::fs::metadata(&target) {
            Ok(meta) => !meta.is_file(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("inspecting export target {}", target.display()));
            }
        };
        if direct_special {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .with_context(|| format!("opening {}", target.display()))?;
            let n = closed.write_derived_ntriples(&mut file)?;
            file.flush()?;
            n
        } else {
            let (tmp_path, mut tmp_file) = create_sibling_temp(&target)?;
            let mut guard = TempFileGuard::new(tmp_path.clone());
            let n = closed.write_derived_ntriples(&mut tmp_file)?;
            tmp_file.flush()?;
            drop(tmp_file);
            std::fs::rename(&tmp_path, &target).with_context(|| {
                format!("renaming {} to {}", tmp_path.display(), target.display())
            })?;
            guard.disarm();
            n
        }
    };
    bar.finish();
    let total_ms = t_total.elapsed().as_millis() as u64;
    progress_note!(
        "{emitted} inferred triples exported ({} rules, reason {} ms, total {} ms, peak {} bytes{})",
        report.rules,
        reason_ms,
        total_ms,
        report.peak_bytes,
        if compact_preds.is_empty() {
            String::new()
        } else {
            format!("; compact: {}", compact_preds.join(", "))
        }
    );
    Ok(())
}

#[cfg(test)]
mod infer_cli_tests {
    #[cfg(feature = "reasoning")]
    use super::export as export_cli;
    use super::*;
    use crate::cli::common::LogFormat;
    use crate::{Cli, Cmd, THREAD_STACK};
    use clap::{Parser, error::ErrorKind};

    #[cfg(feature = "reasoning")]
    #[test]
    fn infer_reads_ontology_policy_rdf_xml() {
        let dir = tempfile::tempdir().unwrap();
        let policy = dir.path().join("ont-policy.rdf");
        std::fs::write(
            &policy,
            r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
            xmlns:dm="http://jena.hpl.hp.com/schemas/2003/03/ont-manager#">
            <rdf:Description><dm:processImports>false</dm:processImports></rdf:Description>
        </rdf:RDF>"#,
        )
        .unwrap();
        let i = cli_inputs(&[], &[], None, None, Some(&policy))
            .unwrap()
            .unwrap();
        assert_eq!(i.imports, sparkles_reasoner::ImportMode::None);
    }

    #[test]
    fn legacy_and_explicit_infer_parsing() {
        std::thread::Builder::new()
            .stack_size(THREAD_STACK)
            .spawn(|| {
                let legacy = Cli::try_parse_from([
                    "sparkles",
                    "infer",
                    "--ont-policy",
                    "ont-policy.rdf",
                    "--log-format",
                    "json",
                    "--loc",
                    "run",
                    "--check",
                ])
                .unwrap();
                assert!(matches!(legacy.log_format, LogFormat::Json));
                let Cmd::Infer(InferCommandArgs {
                    cmd: None, args, ..
                }) = legacy.cmd
                else {
                    panic!("expected legacy inference");
                };
                assert_eq!(args.run.loc, Some(PathBuf::from("run")));
                assert!(args.run.check);
                assert_eq!(args.run.ont_policy, Some(PathBuf::from("ont-policy.rdf")));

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
                assert!(explicit.store.no_validate);
                assert!(matches!(explicit.log_format, LogFormat::Json));
                let Cmd::Infer(InferCommandArgs {
                    cmd: Some(InferCmd::Run { run, .. }),
                    ..
                }) = explicit.cmd
                else {
                    panic!("expected explicit materialization");
                };
                assert_eq!(run.loc, Some(PathBuf::from("run")));
                assert!(run.full && run.check);
                assert_eq!(run.checks, ["disjoint-classes", "same-different"]);
                assert_eq!(run.closure, "none");

                // a server takes the place of the required --loc
                for command in [&["infer"][..], &["infer", "run"]] {
                    let remote = [
                        "--dry-run",
                        "--server",
                        "http://localhost",
                        "--dataset",
                        "ds",
                    ];
                    let args = ["sparkles"].iter().chain(command).chain(&remote);
                    let Cmd::Infer(parsed) = Cli::try_parse_from(args).unwrap().cmd else {
                        panic!("expected a remote preview");
                    };
                    let (run, remote) = match parsed.cmd {
                        Some(InferCmd::Run { run, remote }) => (*run, remote),
                        _ => (parsed.args.run, parsed.remote),
                    };
                    assert_eq!(run.loc, None);
                    assert_eq!(remote.server.as_deref(), Some("http://localhost"));
                }

                let export_count = Cli::try_parse_from([
                    "sparkles",
                    "infer",
                    "export",
                    "--loc",
                    "db",
                    "--profile",
                    "owl-rl",
                    "--count-only",
                    "--format",
                    "json",
                    "--max-inferred",
                    "0",
                ])
                .unwrap();
                let Cmd::Infer(InferCommandArgs {
                    cmd: Some(InferCmd::Export(exp)),
                    ..
                }) = export_count.cmd
                else {
                    panic!("expected export subcommand");
                };
                assert_eq!(exp.loc, PathBuf::from("db"));
                assert_eq!(exp.profile.as_deref(), Some("owl-rl"));
                assert!(exp.count_only);
                assert!(exp.output.is_none());
                assert_eq!(exp.max_inferred, 0);

                let flag_export = Cli::try_parse_from([
                    "sparkles",
                    "infer",
                    "--loc",
                    "db",
                    "--profile",
                    "owl-rl",
                    "--export",
                    "-",
                ])
                .unwrap();
                let Cmd::Infer(InferCommandArgs {
                    cmd: None, args, ..
                }) = flag_export.cmd
                else {
                    panic!("expected flag-based export");
                };
                assert_eq!(args.export, Some(PathBuf::from("-")));
                assert!(!args.count_only);

                for (args, expected) in [
                    (&["infer"][..], ErrorKind::MissingRequiredArgument),
                    (&["infer", "run"][..], ErrorKind::MissingRequiredArgument),
                    (
                        &[
                            "infer",
                            "run",
                            "--dry-run",
                            "--loc",
                            "db",
                            "--server",
                            "http://localhost",
                            "--dataset",
                            "ds",
                        ][..],
                        ErrorKind::ArgumentConflict,
                    ),
                    (
                        &["infer", "export", "--loc", "db"][..],
                        ErrorKind::MissingRequiredArgument,
                    ),
                    (
                        &[
                            "infer",
                            "export",
                            "--loc",
                            "db",
                            "--count-only",
                            "--output",
                            "out.nt",
                        ][..],
                        ErrorKind::ArgumentConflict,
                    ),
                    (
                        &["infer", "--loc", "db", "--count-only", "--export", "out.nt"][..],
                        ErrorKind::ArgumentConflict,
                    ),
                    (
                        &["infer", "--loc", "db", "--count-only", "--full"][..],
                        ErrorKind::ArgumentConflict,
                    ),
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

    #[cfg(feature = "reasoning")]
    #[test]
    fn export_cli_count_only_streaming_and_preflight() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        let ttl = r#"
@prefix ex: <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:sameTown a owl:SymmetricProperty, owl:TransitiveProperty ;
    rdfs:domain ex:Person .
ex:a ex:sameTown ex:b .
ex:b ex:sameTown ex:c .
ex:c ex:sameTown ex:d .
"#;
        store
            .load(&[sparkles::io::Source::from_bytes(
                ttl.as_bytes().to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let head_before = store.head_commit().seq;
        drop(store);

        // 1. --count-only succeeds and writes nothing to the store.
        export_cli(
            InferExportArgs {
                loc: db.clone(),
                profile: Some("owl-rl".into()),
                rules: None,
                vocab: Vec::new(),
                geo_default_geometry: false,
                data_graphs: Vec::new(),
                ontology_graphs: Vec::new(),
                imports: None,
                location_mapping: None,
                threads: Some(1),
                max_inferred: 0,
                format: "json".into(),
                count_only: true,
                output: None,
                quiet: QuietArg::default(),
            },
            StoreOptions::default(),
        )
        .unwrap();

        // 2. Streaming N-Triples export to file writes atomically and matches exact count.
        let out_file = dir.path().join("derived.nt");
        export_cli(
            InferExportArgs {
                loc: db.clone(),
                profile: Some("owl-rl".into()),
                rules: None,
                vocab: Vec::new(),
                geo_default_geometry: false,
                data_graphs: Vec::new(),
                ontology_graphs: Vec::new(),
                imports: None,
                location_mapping: None,
                threads: Some(1),
                max_inferred: 0,
                format: "text".into(),
                count_only: false,
                output: Some(out_file.clone()),
                quiet: QuietArg::default(),
            },
            StoreOptions::default(),
        )
        .unwrap();
        let exported = std::fs::read_to_string(&out_file).unwrap();
        let exported_lines: Vec<&str> = exported.lines().collect();
        // Verify valid N-Triples parse cleanly and match `infer`.
        let parsed: Vec<oxrdf::Triple> =
            oxrdfio::RdfParser::from_format(sparkles::io::RdfFormat::NTriples)
                .for_reader(exported.as_bytes())
                .map(|r| r.map(|q| oxrdf::Triple::new(q.subject, q.predicate, q.object)))
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
        assert_eq!(parsed.len(), exported_lines.len());

        let store = Store::open(&db, StoreOptions::default()).unwrap();
        assert_eq!(
            store.head_commit().seq,
            head_before,
            "export must be read-only"
        );
        let (expected, _) = sparkles_reasoner::infer(
            store.snapshot(),
            &sparkles_reasoner::Profile::OwlRl,
            &sparkles_reasoner::ReasonOptions {
                threads: Some(1),
                closure_operators: false,
                same_as_compression: false,
                ..Default::default()
            },
        )
        .unwrap();
        let mut got_set: Vec<String> = parsed.iter().map(ToString::to_string).collect();
        got_set.sort();
        let mut exp_set: Vec<String> = expected.iter().map(ToString::to_string).collect();
        exp_set.sort();
        assert_eq!(got_set, exp_set);
        let exact = expected.len();
        drop(store);

        // 3. Preflight --max-inferred fails BEFORE creating output file on exact - 1.
        let blocked_file = dir.path().join("should_not_exist.nt");
        let err = export_cli(
            InferExportArgs {
                loc: db.clone(),
                profile: Some("owl-rl".into()),
                rules: None,
                vocab: Vec::new(),
                geo_default_geometry: false,
                data_graphs: Vec::new(),
                ontology_graphs: Vec::new(),
                imports: None,
                location_mapping: None,
                threads: Some(1),
                max_inferred: exact - 1,
                format: "text".into(),
                count_only: false,
                output: Some(blocked_file.clone()),
                quiet: QuietArg::default(),
            },
            StoreOptions::default(),
        )
        .expect_err("exact - 1 must fail preflight");
        assert!(
            err.downcast_ref::<sparkles_reasoner::InferredLimitExceeded>()
                .is_some(),
            "expected InferredLimitExceeded, got {err:#}"
        );
        assert!(
            !blocked_file.exists(),
            "output file must not be created when max-inferred preflight fails"
        );
        // No leftover temp sibling files.
        let leftover: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".sparkles-infer-export-")
            })
            .collect();
        assert!(leftover.is_empty(), "leftover temp files: {leftover:?}");

        // 4. Exact --max-inferred succeeds.
        let exact_file = dir.path().join("exact.nt");
        export_cli(
            InferExportArgs {
                loc: db.clone(),
                profile: Some("owl-rl".into()),
                rules: None,
                vocab: Vec::new(),
                geo_default_geometry: false,
                data_graphs: Vec::new(),
                ontology_graphs: Vec::new(),
                imports: None,
                location_mapping: None,
                threads: Some(1),
                max_inferred: exact,
                format: "text".into(),
                count_only: false,
                output: Some(exact_file.clone()),
                quiet: QuietArg::default(),
            },
            StoreOptions::default(),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&exact_file).unwrap(), exported);

        // 5. Special non-regular path (`/dev/null`) streams directly without temp+rename.
        #[cfg(unix)]
        {
            export_cli(
                InferExportArgs {
                    loc: db.clone(),
                    profile: Some("owl-rl".into()),
                    rules: None,
                    vocab: Vec::new(),
                    geo_default_geometry: false,
                    data_graphs: Vec::new(),
                    ontology_graphs: Vec::new(),
                    imports: None,
                    location_mapping: None,
                    threads: Some(1),
                    max_inferred: exact,
                    format: "text".into(),
                    count_only: false,
                    output: Some(PathBuf::from("/dev/null")),
                    quiet: QuietArg::default(),
                },
                StoreOptions::default(),
            )
            .expect("streaming export to /dev/null must succeed");

            // 6. Metadata error other than NotFound (parent is a regular file -> NotADirectory)
            //    must be propagated instead of swallowed.
            let bad_target = exact_file.join("child.nt");
            let err = export_cli(
                InferExportArgs {
                    loc: db,
                    profile: Some("owl-rl".into()),
                    rules: None,
                    vocab: Vec::new(),
                    geo_default_geometry: false,
                    data_graphs: Vec::new(),
                    ontology_graphs: Vec::new(),
                    imports: None,
                    location_mapping: None,
                    threads: Some(1),
                    max_inferred: exact,
                    format: "text".into(),
                    count_only: false,
                    output: Some(bad_target),
                    quiet: QuietArg::default(),
                },
                StoreOptions::default(),
            )
            .expect_err("non-NotFound metadata error must propagate");
            assert!(
                err.to_string().contains("inspecting export target"),
                "expected metadata inspection error, got {err:#}"
            );
        }
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn export_cli_large_sameas_chain_count_only_and_max_inferred_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sameas_db");
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        let mut ttl = String::from(
            "@prefix ex: <http://ex.org/> .\n@prefix owl: <http://www.w3.org/2002/07/owl#> .\n",
        );
        for i in 0..5_000 {
            ttl.push_str(&format!("ex:a{i} owl:sameAs ex:a{} .\n", i + 1));
        }
        store
            .load(&[sparkles::io::Source::from_bytes(
                ttl.into_bytes(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        drop(store);

        let t0 = std::time::Instant::now();
        export_cli(
            InferExportArgs {
                loc: db.clone(),
                profile: Some("owl-rl".into()),
                rules: None,
                vocab: Vec::new(),
                geo_default_geometry: false,
                data_graphs: Vec::new(),
                ontology_graphs: Vec::new(),
                imports: None,
                location_mapping: None,
                threads: Some(1),
                max_inferred: 0,
                format: "json".into(),
                count_only: true,
                output: None,
                quiet: QuietArg::default(),
            },
            StoreOptions::default(),
        )
        .expect("--count-only on 5,000-alias sameAs chain must succeed");
        assert!(
            t0.elapsed().as_secs() < 15,
            "--count-only took too long: {:?}",
            t0.elapsed()
        );

        let blocked = dir.path().join("blocked.nt");
        let t1 = std::time::Instant::now();
        let err = export_cli(
            InferExportArgs {
                loc: db,
                profile: Some("owl-rl".into()),
                rules: None,
                vocab: Vec::new(),
                geo_default_geometry: false,
                data_graphs: Vec::new(),
                ontology_graphs: Vec::new(),
                imports: None,
                location_mapping: None,
                threads: Some(1),
                max_inferred: 1_000,
                format: "text".into(),
                count_only: false,
                output: Some(blocked.clone()),
                quiet: QuietArg::default(),
            },
            StoreOptions::default(),
        )
        .expect_err("--max-inferred 1000 must reject 25M sameAs closure");
        assert!(
            err.downcast_ref::<sparkles_reasoner::InferredLimitExceeded>()
                .is_some(),
            "expected InferredLimitExceeded, got {err:#}"
        );
        assert!(
            t1.elapsed().as_secs() < 15,
            "--max-inferred 1000 rejection took too long: {:?}",
            t1.elapsed()
        );
        assert!(!blocked.exists());
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn cli_profile_auto_persists_reroutes_on_bare_rerun_and_keeps_query_default_independent() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        store
            .load(&[sparkles::io::Source::from_bytes(
                b"@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
                  @prefix ex: <http://example.org/> .\n\
                  ex:Dog rdfs:subClassOf ex:Animal .\n\
                  ex:fido a ex:Dog ; rdfs:label \"Fido\" .\n"
                    .to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        drop(store);

        #[derive(clap::Parser)]
        struct TestCli {
            #[command(flatten)]
            args: InferCommandArgs,
        }
        let parse_args = |argv: &[&str]| -> InferCommandArgs {
            use clap::Parser;
            TestCli::try_parse_from(argv).unwrap().args
        };
        let db_str = db.to_str().unwrap();

        // 1. Run with `--profile auto`: resolves to `rdfs-simple`, persists format 3 record.
        run(
            parse_args(&[
                "infer",
                "--loc",
                db_str,
                "--profile",
                "auto",
                "--threads",
                "1",
            ]),
            StoreOptions::default(),
            true,
        )
        .unwrap();
        let rec1 = state::read_reasoning_file(&db).unwrap();
        assert_eq!(rec1.reasoning_format, 3);
        assert_eq!(rec1.profile, "rdfs-simple");
        assert_eq!(rec1.requested_profile.as_deref(), Some("auto"));
        assert_eq!(rec1.resolved_profile.as_deref(), Some("rdfs-simple"));
        assert_eq!(rec1.router_version, Some(sparkles_reasoner::ROUTER_VERSION));
        assert!(rec1.source_commit.is_some());
        assert!(rec1.program_digest.is_some());

        // 2. Add OWL declaration and run BARE `sparkles infer --loc db` (no `--profile`):
        // must restore `auto` and promote to `owl-rl`!
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        store
            .load(&[sparkles::io::Source::from_bytes(
                b"@prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
                  @prefix ex: <http://example.org/> .\n\
                  ex:Dog a owl:Class .\n"
                    .to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        drop(store);

        run(
            parse_args(&["infer", "--loc", db_str, "--threads", "1"]),
            StoreOptions::default(),
            true,
        )
        .unwrap();
        let rec2 = state::read_reasoning_file(&db).unwrap();
        assert_eq!(rec2.profile, "owl-rl");
        assert_eq!(rec2.requested_profile.as_deref(), Some("auto"));
        assert_eq!(rec2.resolved_profile.as_deref(), Some("owl-rl"));

        // 3. Initial bare CLI run on a fresh database still defaults to `rdfs`.
        let db2 = dir.path().join("db2");
        let store2 = Store::open(&db2, StoreOptions::default()).unwrap();
        store2
            .load(&[sparkles::io::Source::from_bytes(
                b"<http://ex.org/a> <http://ex.org/p> <http://ex.org/b> .\n".to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        drop(store2);
        let db2_str = db2.to_str().unwrap();
        run(
            parse_args(&["infer", "--loc", db2_str, "--threads", "1"]),
            StoreOptions::default(),
            true,
        )
        .unwrap();
        let rec_default = state::read_reasoning_file(&db2).unwrap();
        assert_eq!(rec_default.profile, "rdfs");
        assert_eq!(rec_default.requested_profile.as_deref(), Some("rdfs"));

        // 4. `--query-default auto --query-only --profile auto` stores independent query setting.
        run(
            parse_args(&[
                "infer",
                "--loc",
                db2_str,
                "--query-default",
                "auto",
                "--query-only",
                "--profile",
                "auto",
            ]),
            StoreOptions::default(),
            true,
        )
        .unwrap();
        let qsetting = sparkles::reasoning::setting::read(&db2).unwrap();
        assert_eq!(qsetting.query_reasoning_format, 2);
        assert_eq!(qsetting.default.as_deref(), Some("auto"));
        assert_eq!(qsetting.profile.as_deref(), Some("auto"));
        assert_eq!(qsetting.requested_profile.as_deref(), Some("auto"));
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn bare_cli_rerun_preserves_persisted_promotion_ceiling() {
        #[derive(clap::Parser)]
        struct TestCli {
            #[command(flatten)]
            args: InferCommandArgs,
        }
        let parse_args = |argv: &[&str]| -> InferCommandArgs {
            use clap::Parser;
            TestCli::try_parse_from(argv).unwrap().args
        };
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        store
            .load(&[sparkles::io::Source::from_bytes(
                b"@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
                  @prefix ex: <http://example.org/> .\n\
                  ex:Dog rdfs:subClassOf ex:Animal .\n\
                  ex:fido a ex:Dog .\n"
                    .to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        drop(store);

        let db_str = db.to_str().unwrap();
        run(
            parse_args(&[
                "infer",
                "--loc",
                db_str,
                "--profile",
                "auto",
                "--threads",
                "1",
            ]),
            StoreOptions::default(),
            true,
        )
        .unwrap();
        let mut rec1 = state::read_reasoning_file(&db).unwrap();
        assert_eq!(rec1.profile, "rdfs-simple");
        // Persist an explicit promotion ceiling of "rdfs" (e.g. set via HTTP or config).
        rec1.promotion_ceiling = Some("rdfs".to_string());
        state::write_reasoning_file(&db, Some(&rec1)).unwrap();

        // Add an OWL declaration that would otherwise promote to owl-rl.
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        store
            .load(&[sparkles::io::Source::from_bytes(
                b"@prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
                  @prefix ex: <http://example.org/> .\n\
                  ex:Dog a owl:Class .\n"
                    .to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        drop(store);

        // Bare CLI rerun must enforce AND preserve the persisted promotion ceiling.
        run(
            parse_args(&["infer", "--loc", db_str, "--threads", "1"]),
            StoreOptions::default(),
            true,
        )
        .unwrap();
        let rec2 = state::read_reasoning_file(&db).unwrap();
        assert_eq!(rec2.requested_profile.as_deref(), Some("auto"));
        assert_eq!(rec2.profile, "rdfs");
        assert_eq!(rec2.resolved_profile.as_deref(), Some("rdfs"));
        assert_eq!(rec2.promotion_ceiling.as_deref(), Some("rdfs"));
        assert!(
            rec2.route_reasons
                .iter()
                .any(|r| r == "promotion-capped-by-ceiling"),
            "expected promotion-capped-by-ceiling, got {:?}",
            rec2.route_reasons
        );
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn diagnostics_and_error_paths_sanitize_terminal_controls_without_altering_json() {
        use sparkles_reasoner::diagnostics::{
            Basis, CheckOutcome, CheckStatus, Closure, DiagnosticsReport, Finding, ReportStatus,
            Severity,
        };

        let raw_msg = "ex:a is invalid \x1b[31mred\x1b]0;pwn\x07\r\n\u{9b}1mC1";
        let raw_rule = "cax-\x1b[31mdw\u{9b}0m";
        let raw_err = "boom \x1b[2J\u{9d}osc\x07";
        let raw_graph = "http://ex.org/g\x1b[31m\u{9b}m";

        let report = DiagnosticsReport {
            commit: 1,
            computed_at: "2026-01-01T00:00:00Z".to_owned(),
            inferences: false,
            closure: Closure::Subclass,
            status: ReportStatus::ViolationsFound,
            graphs: vec![raw_graph.to_owned()],
            checks: vec![CheckOutcome {
                id: "chk\x1b[31m",
                rules: &["cax-dw"],
                severity: Severity::Inconsistency,
                status: CheckStatus::Error,
                findings: 1,
                millis: 1,
                error: Some(raw_err.to_owned()),
            }],
            findings: vec![Finding {
                check: "cax-dw",
                rule: raw_rule,
                severity: Severity::Inconsistency,
                basis: Basis::Asserted,
                focus: oxrdf::NamedNode::new_unchecked("http://ex.org/a").into(),
                evidence: Vec::new(),
                message: raw_msg.to_owned(),
            }],
        };
        let json_payload = serde_json::json!({
            "findings": [{ "rule": raw_rule, "message": raw_msg }],
            "scope": { "inferences": { "included": false, "stale": false } }
        });

        let mut buf = Vec::new();
        write_diagnostics(&mut buf, &report, &json_payload).unwrap();
        let rendered = String::from_utf8(buf).unwrap();
        assert!(!rendered.contains('\x1b'), "{rendered}");
        assert!(!rendered.contains('\x07'), "{rendered}");
        assert!(!rendered.contains('\r'), "{rendered}");
        assert!(!rendered.contains('\u{9b}'), "{rendered}");
        assert!(!rendered.contains('\u{9d}'), "{rendered}");
        assert!(rendered.contains("\\u{1b}"), "{rendered}");
        assert!(rendered.contains("\\u{9b}"), "{rendered}");
        // Structured JSON value remains completely untouched.
        assert_eq!(json_payload["findings"][0]["message"], raw_msg);

        // Remote budget refusal & unknown format errors sanitize human output, keep structured JSON untouched.
        let human_budget = format_cli_error("budget \x1b[31mexceeded\u{9b}0m\x07", false);
        assert!(!human_budget.contains('\x1b'), "{human_budget}");
        assert!(!human_budget.contains('\u{9b}'), "{human_budget}");
        assert!(!human_budget.contains('\x07'), "{human_budget}");
        assert!(human_budget.contains("\\u{1b}"), "{human_budget}");

        let json_budget = format_cli_error("budget \x1b[31mexceeded\u{9b}0m\x07", true);
        assert_eq!(json_budget, "error: budget \x1b[31mexceeded\u{9b}0m\x07");

        let bad_fmt = "bogus\x1b[31m\n\u{9b}1m";
        let human_fmt = format_unknown_explain_format(bad_fmt, false);
        assert!(!human_fmt.contains('\x1b'), "{human_fmt}");
        assert!(!human_fmt.contains('\u{9b}'), "{human_fmt}");
        assert!(!human_fmt.contains('\n'), "{human_fmt}");
        assert!(human_fmt.contains("\\u{1b}"), "{human_fmt}");

        let json_fmt = format_unknown_explain_format(bad_fmt, true);
        assert_eq!(
            json_fmt,
            format!("error: unknown format '{bad_fmt}' (expected text, json or mermaid)")
        );

        let human_raw_conflict = format_raw_format_conflict(bad_fmt, false);
        assert!(!human_raw_conflict.contains('\x1b'), "{human_raw_conflict}");
        assert!(
            !human_raw_conflict.contains('\u{9b}'),
            "{human_raw_conflict}"
        );
        let json_raw_conflict = format_raw_format_conflict(bad_fmt, true);
        assert_eq!(
            json_raw_conflict,
            format!("error: --raw and --format {bad_fmt} cannot be used together")
        );

        let evil_arg = "bad\x1b[31mred\x1b]0;pwn\x07\r\n\u{9b}1m\u{9d}";
        for (human, structured, expected_structured) in [
            (
                format_unknown_closure(evil_arg, false),
                format_unknown_closure(evil_arg, true),
                format!("error: unknown closure '{evil_arg}' (expected subclass or none)"),
            ),
            (
                format_unknown_diagnostics_check(evil_arg, false),
                format_unknown_diagnostics_check(evil_arg, true),
                format!("error: unknown diagnostics check '{evil_arg}'"),
            ),
            (
                format_invalid_diagnostics_graph(evil_arg, false),
                format_invalid_diagnostics_graph(evil_arg, true),
                format!("error: --graph must be default or an absolute IRI, not '{evil_arg}'"),
            ),
        ] {
            assert!(!human.contains('\x1b'), "{human}");
            assert!(!human.contains('\x07'), "{human}");
            assert!(!human.contains('\r'), "{human}");
            assert!(!human.contains('\n'), "{human}");
            assert!(!human.contains('\u{9b}'), "{human}");
            assert!(!human.contains('\u{9d}'), "{human}");
            assert!(human.contains("\\u{1b}"), "{human}");
            assert!(human.contains("\\u{9b}"), "{human}");
            assert_eq!(structured, expected_structured);
        }
    }

    #[cfg(feature = "reasoning")]
    #[test]
    fn local_justified_diagnostics_mermaid_preserves_stale_status_checks_and_justifications() {
        use sparkles_reasoner::diagnostics::{Closure, DiagnoseOptions};

        #[derive(clap::Parser)]
        struct TestCli {
            #[command(flatten)]
            args: InferCommandArgs,
        }
        let parse_args = |argv: &[&str]| -> InferCommandArgs {
            use clap::Parser;
            TestCli::try_parse_from(argv).unwrap().args
        };

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("diag_db");
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        store
            .load(&[sparkles::io::Source::from_bytes(
                b"@prefix ex: <http://ex.org/> .\n\
                  @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
                  @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
                  ex:A owl:disjointWith ex:B .\n\
                  ex:Sub rdfs:subClassOf ex:A .\n\
                  ex:x a ex:Sub, ex:B .\n\
                  ex:y a ex:Sub, ex:B .\n"
                    .to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        drop(store);

        // Materialize OWL 2 RL inferences so ex:x and ex:y derive ex:A and trigger disjoint-classes.
        run(
            parse_args(&[
                "infer",
                "--loc",
                db.to_str().unwrap(),
                "--profile",
                "owl-rl",
                "--threads",
                "1",
            ]),
            StoreOptions::default(),
            true,
        )
        .unwrap();

        // Advance the store by one commit without re-materializing so inferences become stale.
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        store
            .load(&[sparkles::io::Source::from_bytes(
                b"@prefix ex: <http://ex.org/> .\nex:extra ex:p \"1\" .\n".to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        drop(store);

        let info = state::read_reasoning_file(&db);
        let store = Store::open(&db, StoreOptions::default()).unwrap();
        let prefixes: Vec<(String, String)> = store.prefixes().into_iter().collect();
        let dataset = sparkles::Dataset::from_store(store);
        let dopts = DiagnoseOptions {
            checks: vec!["disjoint-classes".into()],
            limit: 1,
            inferences: true,
            graphs: Vec::new(),
            closure: Closure::Subclass,
            timeout: None,
            prefixes: prefixes.clone(),
            grant: None,
        };

        // 1. Justified run with max_checks = 0 (incomplete supports) + stale + truncated check.
        let (_report, j_incomplete, supports_incomplete) =
            match evaluate_local_diagnostics("diag_db", &dataset, info.as_ref(), &dopts, true, 0) {
                Ok(v) => v,
                Err(LocalDiagnosticsError::Invalid(e) | LocalDiagnosticsError::Other(e)) => {
                    panic!("diagnostics failed: {e:#}")
                }
            };
        assert!(!supports_incomplete.unwrap().supports.complete);
        assert_eq!(j_incomplete["scope"]["inferences"]["stale"], true);
        assert_eq!(j_incomplete["scope"]["inferences"]["commitsSince"], 1);
        assert_eq!(j_incomplete["justificationsComplete"], false);

        let mmd_incomplete = diagnostics_mermaid(&prefixes, &j_incomplete);
        assert!(
            mmd_incomplete.starts_with("flowchart TD\n"),
            "{mmd_incomplete}"
        );
        assert!(
            mmd_incomplete.contains("✗ disjoint-classes at"),
            "{mmd_incomplete}"
        );
        assert!(
            mmd_incomplete.contains("Stale inferences #40;1 commit behind#41;"),
            "{mmd_incomplete}"
        );
        assert!(
            mmd_incomplete.contains("Check disjoint-classes truncated"),
            "{mmd_incomplete}"
        );
        assert!(
            mmd_incomplete.contains("Support search incomplete"),
            "{mmd_incomplete}"
        );

        // 2. Justified run with full support search still preserves stale + truncated metadata alongside TBox/ABox nodes.
        let (_report, mut j_supported, supports_full) =
            match evaluate_local_diagnostics("diag_db", &dataset, info.as_ref(), &dopts, true, 500)
            {
                Ok(v) => v,
                Err(LocalDiagnosticsError::Invalid(e) | LocalDiagnosticsError::Other(e)) => {
                    panic!("diagnostics failed: {e:#}")
                }
            };
        assert!(supports_full.unwrap().supports.complete);
        let mmd_supported = diagnostics_mermaid(&prefixes, &j_supported);
        assert!(mmd_supported.contains(":::tbox"), "{mmd_supported}");
        assert!(mmd_supported.contains(":::abox"), "{mmd_supported}");
        assert!(
            mmd_supported.contains("Stale inferences #40;1 commit behind#41;"),
            "{mmd_supported}"
        );
        assert!(
            mmd_supported.contains("Check disjoint-classes truncated"),
            "{mmd_supported}"
        );

        // 3. Diagnostics status "incomplete" is also preserved in Mermaid output.
        j_supported["status"] = "incomplete".into();
        let mmd_status_incomplete = diagnostics_mermaid(&prefixes, &j_supported);
        assert!(
            mmd_status_incomplete.contains("Diagnostics incomplete"),
            "{mmd_status_incomplete}"
        );
    }
}
