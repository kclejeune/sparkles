//! `sparkles infer`: materialize inferences, check consistency diagnostics, explain
//! derivations (`--why` / `--why-not`), and compare entailment diffs (`--diff`).

#[cfg(feature = "reasoning")]
use super::branch;
#[cfg(feature = "reasoning")]
use crate::cli::common::{no_limit_if_zero, open_for_write, validation_note, validation_timeout};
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
    pub args: InferArgs,
}

#[derive(Subcommand)]
pub enum InferCmd {
    /// Materialize inferences, optionally checking for inconsistencies afterward
    Run(InferRunArgs),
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
}

#[derive(clap::Args)]
pub struct InferRunArgs {
    #[arg(long, required = true)]
    pub loc: Option<PathBuf>,
    /// rdfs (the default), rdfs-simple or owl-rl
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
    /// text or json (with --check also turtle)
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
    /// Load again the imports that earlier runs fetched
    #[arg(long)]
    pub refresh_imports: bool,
    /// Threads that the run evaluates rules on (default: all cores)
    #[arg(long, value_name = "N")]
    pub threads: Option<usize>,
    /// The derived triples the run may produce before it fails (0: no limit)
    #[arg(long, value_name = "N", default_value_t = state::DEFAULT_REASON_MAX_INFERRED)]
    pub max_inferred: usize,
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
    let InferCommandArgs { cmd, args } = cmd_args;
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
        eprintln!("removed {n} inferred triples");
        return Ok(());
    }
    if explicit_run || !check || profile.is_some() || rules.is_some() || !extras.is_empty() {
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
            reasoning::diagnostics_json(&name, diagnostic_dataset.store(), info.as_ref(), &dopts)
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
        Some(t) => match Duration::try_from_secs_f64(t) {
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

#[cfg(test)]
mod infer_cli_tests {
    use super::*;
    use crate::cli::common::LogFormat;
    use crate::{Cli, Cmd, THREAD_STACK};
    use clap::{Parser, error::ErrorKind};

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
                let Cmd::Infer(InferCommandArgs { cmd: None, args }) = legacy.cmd else {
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
                let Cmd::Infer(InferCommandArgs {
                    cmd: Some(InferCmd::Run(run)),
                    ..
                }) = explicit.cmd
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
