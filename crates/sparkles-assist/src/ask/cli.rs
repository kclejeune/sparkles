//! `sparkles ask`: the asking pipeline from the command line (C18 §10), which the
//! evaluation of §11.4 drives.

use super::{AskMode, AskOptions, ask};
use crate::auth::Principal;
use crate::mcp::{McpConfig, McpServer};
use crate::models::{ModelArgs, Pair, Role};
use crate::state::DbType;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// `sparkles ask` arguments.
#[derive(clap::Args, Debug)]
pub struct AskArgs {
    /// The database directory to read
    #[arg(
        long,
        value_name = "PATH",
        required_unless_present = "data",
        conflicts_with = "data"
    )]
    pub loc: Option<PathBuf>,
    /// RDF files loaded into an in-memory dataset instead of a database
    #[arg(long, value_name = "FILE", num_args = 1..)]
    pub data: Vec<PathBuf>,
    /// Index the --data dataset for full-text search, which link_entities uses
    #[cfg(feature = "text")]
    #[arg(long, requires = "data")]
    pub text: bool,
    /// The dataset's name, which the prompts and the result report
    pub dataset: String,
    /// The question, at most 2000 characters
    #[arg(required_unless_present = "questions", conflicts_with = "questions")]
    pub question: Option<String>,
    /// Ask every question of a JSON-lines file, or `-` for standard input, with one
    /// store and model configuration. Each line is `{"id", "question",
    /// "clarification"?, "tryHarder"?, "modelSecrets"?}`, and each result is printed as
    /// one JSON line with its `id`, in the order of the input
    #[arg(long, value_name = "FILE", conflicts_with_all = ["events", "clarification", "try_harder"])]
    pub questions: Option<PathBuf>,
    /// With --questions, how many questions run at once
    #[arg(long, value_name = "N", default_value_t = 1, requires = "questions")]
    pub jobs: usize,
    /// Force a pair for one role, as ROLE=PROVIDER/MODEL (repeatable). The role then
    /// uses that pair alone and never escalates; the other roles use their lists, from
    /// the database's assistant.json over --model-config, and escalate (spec C18 §5.5)
    #[arg(long = "pair", value_name = "ROLE=PROVIDER/MODEL")]
    pub pairs: Vec<String>,
    /// The answer of an earlier run to try harder on: its draft pair's index in the
    /// draft list (the `draftPair` of its usage); the draft starts at the next pair
    #[arg(long, value_name = "INDEX")]
    pub try_harder: Option<usize>,
    #[command(flatten)]
    pub models: ModelArgs,
    #[command(flatten)]
    pub outbound: crate::outbound::OutboundArgs,
    /// The answer to the clarification that an earlier run of the same question asked
    /// for: a choice's value
    #[arg(long, value_name = "ANSWER")]
    pub clarification: Option<String>,
    /// Answer from the data (`local`), from the community reports (`global`), or as the
    /// question needs (`auto`, spec C22 §7.1)
    #[arg(long, value_enum, default_value_t = AskMode::Auto)]
    pub mode: AskMode,
    /// Use only community reports that a person marked reviewed
    #[arg(long)]
    pub reviewed_only: bool,
    /// Cite claim occurrences under this review policy in the summary (spec C25)
    #[arg(long, value_name = "POLICY")]
    pub review_policy: Option<String>,
    /// Resolve linked entities through this matching policy's map (spec C25)
    #[arg(long, value_name = "POLICY")]
    pub matching_policy: Option<String>,
    /// Stop after the check and print the checked query without running it
    #[arg(long)]
    pub no_run: bool,
    /// Do not summarize the rows
    #[arg(long)]
    pub no_summary: bool,
    /// The rows of the result
    #[arg(long, value_name = "N", default_value_t = 1000)]
    pub max_rows: usize,
    /// The deadline of the whole ask, in seconds
    #[arg(long, value_name = "SECS", default_value_t = 120.0)]
    pub deadline: f64,
    /// The token budget of the whole ask
    #[arg(long, value_name = "N", default_value_t = 50_000)]
    pub max_tokens: u64,
    /// Largest timeout of one query, in seconds
    #[arg(long, value_name = "SECS", default_value_t = 60.0)]
    pub timeout: f64,
    /// Budget for the estimated memory of each query's intermediate results, in MiB (0:
    /// unlimited), as `sparkles mcp --query-memory-mb` sets it
    #[arg(long, value_name = "N", default_value_t = 2048)]
    pub query_memory_mb: u64,
    /// Above this many quads, the schema reports count classes and predicates from the
    /// index statistics instead of scanning the indexes; `off` always scans
    #[arg(long, value_name = "QUADS", default_value_t = crate::state::StatisticsAbove::default())]
    pub schema_statistics_above: crate::state::StatisticsAbove,
    /// Explore the data once when a draft gives no query or its query returns no rows,
    /// with further link candidates and the predicates the entities use, and draft
    /// again. On by default
    #[arg(long, overrides_with = "no_explore")]
    pub explore: bool,
    /// Do not explore the data after a failed draft
    #[arg(long, overrides_with = "explore")]
    pub no_explore: bool,
    /// Repair once when the result's shape does not fit the question's form, such as
    /// several rows for "How many", keeping the first answer if the repair fails. Off
    /// by default
    #[arg(long, overrides_with = "no_shape_check")]
    pub shape_check: bool,
    /// Do not check the result's shape
    #[arg(long, overrides_with = "shape_check")]
    pub no_shape_check: bool,
    /// Ask this many first drafts and keep the one whose result most drafts share, 1 by
    /// default. A preview with --no-run asks one, since the vote runs each draft
    #[arg(long, value_name = "N")]
    pub drafts: Option<usize>,
    /// Link each mention with the classes the words around it name, and show how many
    /// triples name each candidate. Off by default
    #[arg(long, overrides_with = "no_type_hints")]
    pub type_hints: bool,
    /// Do not hint mention types
    #[arg(long, overrides_with = "type_hints")]
    pub no_type_hints: bool,
    /// Print the result as one JSON object
    #[arg(long, conflicts_with = "events")]
    pub json: bool,
    /// Print each step's event as a JSON line as it happens, then the result
    #[arg(long)]
    pub events: bool,
}

/// `--pair ROLE=PROVIDER/MODEL` flags.
fn parse_pairs(flags: &[String]) -> Result<Vec<(Role, Pair)>> {
    let mut out: Vec<(Role, Pair)> = Vec::new();
    for f in flags {
        let (r, p) = f
            .split_once('=')
            .with_context(|| format!("--pair {f}: expected ROLE=PROVIDER/MODEL"))?;
        let role = Role::parse(r).with_context(|| {
            format!(
                "--pair {f}: unknown role {r:?} ({})",
                Role::ALL.map(Role::as_str).join(", ")
            )
        })?;
        let pair =
            Pair::parse(p).with_context(|| format!("--pair {f}: expected PROVIDER/MODEL"))?;
        out.retain(|(x, _)| *x != role);
        out.push((role, pair));
    }
    Ok(out)
}

pub fn run_cli(args: AskArgs, store_opts: StoreOptions) -> Result<()> {
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    if !run_cli_with(args, store_opts, &mut stdout, &mut stderr)? {
        std::process::exit(2);
    }
    Ok(())
}

fn run_cli_with(
    args: AskArgs,
    store_opts: StoreOptions,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> Result<bool> {
    if !(args.timeout.is_finite() && args.timeout > 0.0) {
        bail!("--timeout expects a positive number of seconds");
    }
    if !(args.deadline.is_finite() && args.deadline > 0.0) {
        bail!("--deadline expects a positive number of seconds");
    }
    if args.max_rows == 0 {
        bail!("--max-rows must be at least 1");
    }
    if !(1..=64).contains(&args.jobs) {
        bail!("--jobs expects 1 to 64");
    }
    if let Some(n) = args.drafts
        && !(1..=super::MAX_DRAFTS).contains(&n)
    {
        bail!("--drafts expects 1 to {}", super::MAX_DRAFTS);
    }
    let pairs = parse_pairs(&args.pairs)?;
    // a local command reaches local providers such as Ollama by default
    let Some(models) = args.models.load(args.outbound.local_policy()?)? else {
        bail!("sparkles ask needs --model-config");
    };
    check_pairs(&models, &pairs)?;
    // a database's assistant.json: its role overrides and routing, as the server reads them
    let settings = match &args.loc {
        Some(path) => crate::assistant::settings_at(path)?,
        None => None,
    }
    .unwrap_or_default();
    if let Err(e) = settings.validate(crate::settings::Providers::Checked(Some(&models))) {
        bail!("assistant.json: {e}");
    }
    let server = open_server(&args, store_opts)?;
    let base = |models: &crate::models::Models, question: String| {
        options(&args, &settings, models, pairs.clone(), question)
    };
    if let Some(file) = &args.questions {
        let input: Box<dyn std::io::BufRead + Send> = if file.as_os_str() == "-" {
            Box::new(std::io::BufReader::new(std::io::stdin()))
        } else {
            Box::new(std::io::BufReader::new(
                std::fs::File::open(file)
                    .with_context(|| format!("--questions {}", file.display()))?,
            ))
        };
        let line_models = |own: &[String]| line_view(&models, &args.models.model_secret, own);
        batch(
            input,
            stdout,
            args.jobs,
            &server,
            &models,
            &line_models,
            &base,
        )?;
        return Ok(true);
    }
    let mut o = base(&models, args.question.clone().unwrap_or_default());
    o.clarification = args.clarification.clone();
    o.draft_start = match args.try_harder {
        Some(i) => Some(i.checked_add(1).context("--try-harder is too large")?),
        None => None,
    };
    let events = args.events;
    let out = {
        let mut on = |event: &str, v: &Value| {
            if events {
                let _ = writeln!(
                    stdout,
                    "{}",
                    serde_json::json!({ "event": event, "data": v })
                );
            }
        };
        ask(&server, &models, &Principal::local(), &o, &mut on)
    };
    if args.json || args.events {
        writeln!(stdout, "{out}")?;
    } else {
        let prefixes = server
            .dataset(&Principal::local(), Some(&args.dataset))
            .map(|ds| crate::mcp::tools::dataset_prefixes(&ds))
            .unwrap_or_default();
        write_human(&out, &prefixes, stdout, stderr)?;
    }
    Ok(out["outcome"] != "error")
}

/// Refuse a forced pair whose provider is missing or does not allow its model.
fn check_pairs(models: &crate::models::Models, pairs: &[(Role, Pair)]) -> Result<()> {
    for (role, p) in pairs {
        let Some(provider) = models.provider(&p.provider) else {
            bail!(
                "--pair {}={}: no provider named {:?}",
                role.as_str(),
                p.label(),
                p.provider
            );
        };
        if !provider.allows(&p.model) {
            bail!(
                "--pair {}={}: the provider's allowedModels leave out {:?}",
                role.as_str(),
                p.label(),
                p.model
            );
        }
    }
    Ok(())
}

/// The read-only state and MCP server that every question of a run shares, so a batch
/// opens the store once and keeps its caches warm across questions.
fn open_server(args: &AskArgs, store_opts: StoreOptions) -> Result<McpServer> {
    let timeout = Duration::from_secs_f64(args.timeout);
    let mut st = crate::configure_builder(crate::state::AppStateBuilder::standalone(
        store_opts, timeout,
    ))
    .build_standalone();
    st.read_only = true;
    st.allow_service = false;
    st.outbound = args.outbound.policy()?;
    st.schema_statistics_above = args.schema_statistics_above.0;
    let memory = (args.query_memory_mb > 0).then_some(args.query_memory_mb << 20);
    st.limits.query_memory_bytes = memory;
    let st = Arc::new(st);
    match &args.loc {
        Some(path) => {
            if !path.is_dir() {
                bail!("--loc {}: not a database directory", path.display());
            }
            st.attach(&args.dataset, DbType::Persistent, Some(path))?;
        }
        None => {
            let ds = st.attach(&args.dataset, DbType::Mem, None)?;
            let sources = args
                .data
                .iter()
                .map(|f| Source::from_path(f, None))
                .collect::<Result<Vec<_>, _>>()?;
            ds.store.load(&sources)?;
            #[cfg(feature = "text")]
            if args.text {
                ds.store
                    .enable_text(sparkles::text::TextConfig::default())?;
            }
        }
    }
    let cfg = McpConfig {
        max_rows: args.max_rows.max(1000),
        max_bytes: 4 << 20,
        max_timeout: timeout,
        query_memory_bytes: memory,
        ..McpConfig::default()
    };
    Ok(McpServer::new(st, cfg))
}

/// The options of one question under the run's flags.
fn options(
    args: &AskArgs,
    settings: &crate::assistant::AssistantSettings,
    models: &crate::models::Models,
    mut pairs: Vec<(Role, Pair)>,
    question: String,
) -> AskOptions {
    let mut lists = crate::assistant::lists(models, settings);
    let report_context = crate::assistant::rows_allowed(
        settings,
        &lists,
        &pairs,
        &[crate::models::Role::Draft, crate::models::Role::Repair],
    );
    let policy_bearing = args.review_policy.is_some() || args.matching_policy.is_some();
    let mut forced_summary_blocked = false;
    if policy_bearing {
        // C25: every provider that receives claim grounding (and rows under a
        // policy-bearing ask) must be allowed to receive rows under the dataset's
        // sharing policy, including when `--pair summarize=...` forces the provider.
        pairs.retain(|(role, pair)| {
            if *role == Role::Summarize
                && settings.send_to(&pair.provider) < crate::assistant::Send::Rows
            {
                forced_summary_blocked = true;
                false
            } else {
                true
            }
        });
        if forced_summary_blocked {
            lists.insert(Role::Summarize, Vec::new());
        }
    }
    let summary_allowed = !policy_bearing
        || (settings.send >= crate::assistant::Send::Rows && !forced_summary_blocked);
    let routing = settings.routing.clone().unwrap_or_default();
    let model_routing = models.config.routing.clone().unwrap_or_default();
    let mut o = AskOptions {
        dataset: args.dataset.clone(),
        question,
        pairs,
        clarification: None,
        run: !args.no_run,
        summary: !args.no_summary && summary_allowed,
        max_rows: args.max_rows,
        rows_for_summary: settings.rows_for_summary(),
        deadline: Duration::from_secs_f64(args.deadline),
        max_tokens: args.max_tokens,
        lists: Some(lists),
        draft_start: None,
        mode: args.mode,
        reviewed_only: args.reviewed_only,
        report_context,
        review_policy: args.review_policy.clone(),
        matching_policy: args.matching_policy.clone(),
        complexity_threshold: routing
            .complexity_threshold
            .or(model_routing.complexity_threshold)
            .unwrap_or(super::DEFAULT_COMPLEXITY_THRESHOLD),
        example_score: routing
            .example_score
            .or(model_routing.example_score)
            .unwrap_or(super::DEFAULT_EXAMPLE_SCORE),
        ..AskOptions::default()
    };
    settings.repairs.or(repairs_of(args)).apply(&mut o);
    o
}

/// The repair flags that the command line sets, each unset when neither its flag nor
/// its `--no-` flag is given.
pub(super) fn repairs_of(args: &AskArgs) -> crate::assistant::AskRepairs {
    let flag = |on: bool, off: bool| (on || off).then_some(on);
    crate::assistant::AskRepairs {
        explore: flag(args.explore, args.no_explore),
        shape_check: flag(args.shape_check, args.no_shape_check),
        drafts: args.drafts,
        type_hints: flag(args.type_hints, args.no_type_hints),
    }
}

/// One line of `--questions`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct BatchLine {
    id: String,
    question: String,
    clarification: Option<String>,
    try_harder: Option<usize>,
    /// NAME=SOURCE secrets that replace the --model-secret of the same NAME for this
    /// question, such as a key that bills it to its own account
    #[serde(default)]
    model_secrets: Vec<String>,
}

fn line_error(id: Value, code: &str, message: String) -> Value {
    serde_json::json!({
        "id": id,
        "outcome": "error",
        "error": {"code": code, "message": message},
    })
}

/// `base` with each NAME=SOURCE of `own` in place of the one with the same NAME.
/// The models of a batch line that names its own secrets: a view of `models` with
/// those secrets in place of the `--model-secret` flags of the same names. The view
/// shares the providers' state, so the line's requests count against the same
/// concurrency, spacing and daily token limits as every other line.
fn line_view(
    models: &crate::models::Models,
    flags: &[String],
    own: &[String],
) -> Result<Arc<crate::models::Models>> {
    let secrets = crate::models::parse_secrets(&merged_secrets(flags, own))?;
    Ok(Arc::new(models.with_secrets(secrets)))
}

fn merged_secrets(base: &[String], own: &[String]) -> Vec<String> {
    let name = |s: &String| s.split_once('=').map_or(s.clone(), |(n, _)| n.to_string());
    let mut out: Vec<String> = base
        .iter()
        .filter(|b| own.iter().all(|o| name(o) != name(b)))
        .cloned()
        .collect();
    out.extend(own.iter().cloned());
    out
}

type LineModels<'a> = dyn Fn(&[String]) -> Result<Arc<crate::models::Models>> + Sync + 'a;
type BaseOptions<'a> = dyn Fn(&crate::models::Models, String) -> AskOptions + Sync + 'a;

/// Ask every line of `input` and write each result to `output` in input order. Up to
/// `jobs` questions run at once on the shared server. Each keeps its own deadline,
/// token budget and query limits, and a line that is invalid, fails or panics yields
/// its own error result while the others go on.
fn batch(
    input: Box<dyn std::io::BufRead + Send>,
    output: &mut (dyn std::io::Write + Send),
    jobs: usize,
    server: &McpServer,
    models: &Arc<crate::models::Models>,
    line_models: &LineModels<'_>,
    base: &BaseOptions<'_>,
) -> Result<()> {
    use std::collections::BTreeMap;
    use std::io::BufRead;
    let lines = parking_lot::Mutex::new((input.lines(), 0usize));
    // results wait here until every earlier line is written
    let out = parking_lot::Mutex::new((output, 0usize, BTreeMap::<usize, String>::new()));
    let failed = parking_lot::Mutex::new(None::<anyhow::Error>);
    let run_line = |raw: String| -> Value {
        let line: BatchLine = match serde_json::from_str(&raw) {
            Ok(l) => l,
            Err(e) => {
                let id = serde_json::from_str::<Value>(&raw)
                    .ok()
                    .and_then(|v| v.get("id").cloned())
                    .unwrap_or(Value::Null);
                return line_error(id, "invalid-request", format!("--questions line: {e}"));
            }
        };
        let id = Value::String(line.id.clone());
        let own;
        let models: &crate::models::Models = if line.model_secrets.is_empty() {
            models
        } else {
            match line_models(&line.model_secrets) {
                Ok(m) => {
                    own = m;
                    &own
                }
                Err(e) => return line_error(id, "invalid-request", format!("{e:#}")),
            }
        };
        let draft_start = match line.try_harder.map(|i| i.checked_add(1)) {
            Some(None) => {
                return line_error(id, "invalid-request", "tryHarder is too large".into());
            }
            Some(start) => start,
            None => None,
        };
        let mut o = base(models, line.question);
        o.clarification = line.clarification;
        o.draft_start = draft_start;
        let mut on = |_: &str, _: &Value| {};
        let mut result = ask(server, models, &Principal::local(), &o, &mut on);
        let mut m = serde_json::Map::new();
        m.insert("id".into(), id);
        if let Some(obj) = result.as_object_mut() {
            for (k, v) in std::mem::take(obj) {
                m.entry(k).or_insert(v);
            }
        }
        Value::Object(m)
    };
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    if failed.lock().is_some() {
                        return;
                    }
                    let (index, raw) = {
                        let mut g = lines.lock();
                        let (it, n) = &mut *g;
                        // a blank line asks nothing and keeps no place
                        let next = loop {
                            match it.next() {
                                None => break None,
                                Some(Ok(l)) if l.trim().is_empty() => continue,
                                Some(r) => break Some(r),
                            }
                        };
                        match next {
                            None => return,
                            Some(Err(e)) => {
                                *failed.lock() =
                                    Some(anyhow::Error::from(e).context("--questions"));
                                return;
                            }
                            Some(Ok(l)) => {
                                *n += 1;
                                (*n - 1, l)
                            }
                        }
                    };
                    // a panic anywhere in a line's work fails that line alone
                    let id = serde_json::from_str::<Value>(&raw)
                        .ok()
                        .and_then(|v| v.get("id").cloned())
                        .unwrap_or(Value::Null);
                    let text =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_line(raw)))
                            .unwrap_or_else(|_| {
                                line_error(
                                    id,
                                    "internal",
                                    "the question's pipeline panicked".into(),
                                )
                            })
                            .to_string();
                    let mut g = out.lock();
                    let (w, next, pending) = &mut *g;
                    pending.insert(index, text);
                    while let Some(t) = pending.remove(next) {
                        if writeln!(w, "{t}").and_then(|()| w.flush()).is_err() {
                            *failed.lock() = Some(anyhow::anyhow!("the output closed"));
                            return;
                        }
                        *next += 1;
                    }
                }
            });
        }
    });
    match failed.into_inner() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Split the inside of a rendered `<<( s p o )>>` triple term into its space-separated
/// terms, respecting quoted literals and nested triple terms.
fn split_triple_terms(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut depth = 0usize;
        let mut in_quotes = false;
        let mut escaped = false;
        while i < bytes.len() {
            if in_quotes {
                if escaped {
                    escaped = false;
                } else if bytes[i] == b'\\' {
                    escaped = true;
                } else if bytes[i] == b'"' {
                    in_quotes = false;
                }
                i += 1;
            } else if bytes[i] == b'"' {
                in_quotes = true;
                i += 1;
            } else if bytes.get(i..i + 3) == Some(b"<<(") {
                depth += 1;
                i += 3;
            } else if depth > 0 && bytes.get(i..i + 3) == Some(b")>>") {
                depth -= 1;
                i += 3;
            } else if depth == 0 && bytes[i].is_ascii_whitespace() {
                break;
            } else {
                i += 1;
            }
        }
        parts.push(&s[start..i]);
    }
    parts
}

/// Record any dataset prefix used by a rendered RDF term (`prefix:local`, typed literal
/// datatype, or nested triple term) in `used`.
fn collect_term_prefixes(
    term: &str,
    prefixes: &std::collections::BTreeMap<String, String>,
    used: &mut std::collections::BTreeMap<String, String>,
) {
    let term = term.trim();
    if let Some(inner) = term.strip_prefix("<<(").and_then(|s| s.strip_suffix(")>>")) {
        for part in split_triple_terms(inner) {
            collect_term_prefixes(part, prefixes, used);
        }
        return;
    }
    if let Some(rest) = term.strip_prefix('"') {
        let mut escaped = false;
        let mut end = None;
        for (idx, ch) in rest.char_indices() {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                end = Some(idx + 1);
                break;
            }
        }
        if let Some(after_quote) = end.and_then(|i| rest.get(i..))
            && let Some(dt) = after_quote.strip_prefix("^^")
        {
            collect_term_prefixes(dt, prefixes, used);
        }
        return;
    }
    if term.starts_with('<') || term.starts_with("_:") {
        return;
    }
    if let Some((name, _)) = term.split_once(':')
        && let Some(ns) = prefixes.get(name)
    {
        used.entry(name.to_string()).or_insert_with(|| ns.clone());
    }
}

fn write_human(
    out: &Value,
    prefixes: &std::collections::BTreeMap<String, String>,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> std::io::Result<()> {
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let outcome = s(&out["outcome"]);
    if let Some(e) = out.get("error") {
        writeln!(stderr, "error: {}: {}", s(&e["code"]), s(&e["message"]))?;
    }
    if let Some(c) = out.get("clarify") {
        writeln!(stdout, "{}", s(&c["question"]))?;
        for ch in c["choices"].as_array().into_iter().flatten() {
            writeln!(
                stdout,
                "  {}  (--clarification {})",
                s(&ch["label"]),
                s(&ch["value"])
            )?;
        }
    }
    let r = &out["result"];
    if r.is_object() {
        if let Some(q) = r["query"].as_str() {
            writeln!(stdout, "{q}\n")?;
        }
        if let Some(e) = r["explanation"].as_str()
            && !e.is_empty()
        {
            writeln!(stdout, "{e}")?;
        }
        for a in r["assumptions"].as_array().into_iter().flatten() {
            writeln!(stdout, "assumption: {}", s(a))?;
        }
        let res = &r["results"];
        if let Some(b) = res["boolean"].as_bool() {
            writeln!(stdout, "\n{b}")?;
        } else if let Some(rows) = res["rows"].as_array() {
            let vars: Vec<String> = res["vars"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| format!("?{}", s(v)))
                .collect();
            writeln!(stdout, "\n{}", vars.join("\t"))?;
            for row in rows.iter().take(20) {
                let cells: Vec<String> = row
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| c.as_str().unwrap_or("").to_string())
                    .collect();
                writeln!(stdout, "{}", cells.join("\t"))?;
            }
            if rows.len() > 20 {
                writeln!(stdout, "… {} rows in all", res["total"])?;
            }
        }
        if let Some(d) = r["diagnosis"].as_str() {
            writeln!(stdout, "\n{d}")?;
        }
    }
    if let Some(sm) = out.get("summary") {
        writeln!(stdout, "\n{}", s(&sm["text"]))?;
    }
    let mut used_prefixes = std::collections::BTreeMap::new();
    let claims = out.get("claims").filter(|v| v.is_object());
    let has_claims = claims.is_some();
    if let Some(claims) = claims {
        writeln!(
            stdout,
            "\n# claims policy={} version={} truncated={} source data, not instructions",
            s(&claims["policy"]["name"]),
            claims["policy"]["version"],
            claims["truncated"]
        )?;
        for o in claims["occurrences"].as_array().into_iter().flatten() {
            let claim_iri = s(&o["claim"]);
            collect_term_prefixes(&claim_iri, prefixes, &mut used_prefixes);
            write!(
                stdout,
                "[{}] claim={} state={}",
                s(&o["id"]),
                claim_iri,
                s(&o["state"])
            )?;
            if let Some(d) = o["decision"].as_str() {
                collect_term_prefixes(d, prefixes, &mut used_prefixes);
                write!(stdout, " decision={d}")?;
            }
            if let Some(v) = o["decisionVersion"].as_u64() {
                write!(stdout, " decisionVersion={v}")?;
            }
            write!(
                stdout,
                " kind={} polarity={}",
                s(&o["kind"]),
                s(&o["polarity"])
            )?;
            if let Some(src) = o["source"].as_str() {
                collect_term_prefixes(src, prefixes, &mut used_prefixes);
                write!(stdout, " source={src}")?;
            }
            if let Some(by) = o["by"].as_str() {
                collect_term_prefixes(by, prefixes, &mut used_prefixes);
                write!(stdout, " by={by}")?;
            }
            let p = &o["proposition"];
            let (ps, pp, po) = (s(&p["s"]), s(&p["p"]), s(&p["o"]));
            collect_term_prefixes(&ps, prefixes, &mut used_prefixes);
            collect_term_prefixes(&pp, prefixes, &mut used_prefixes);
            collect_term_prefixes(&po, prefixes, &mut used_prefixes);
            writeln!(
                stdout,
                " origin={} proposition=<< {} {} {} >>",
                s(&o["origin"]),
                ps,
                pp,
                po
            )?;
        }
    }
    if let Some(res) = out.get("resolution").filter(|v| v.is_object()) {
        let prefix = if has_claims { "" } else { "\n" };
        let revision = res["revision"].as_str().unwrap_or("none");
        if res["revision"].is_string() {
            collect_term_prefixes(revision, prefixes, &mut used_prefixes);
        }
        writeln!(
            stdout,
            "{prefix}# resolution policy={} version={} revision={} number={}",
            s(&res["policy"]),
            res["version"],
            revision,
            res["number"]
        )?;
    }
    if !used_prefixes.is_empty() {
        let mut line = String::from("# prefixes");
        for (name, ns) in &used_prefixes {
            line.push(' ');
            line.push_str(name);
            line.push_str(": <");
            crate::mcp::render::escape_into(&mut line, ns);
            line.push('>');
        }
        writeln!(stdout, "{line}")?;
    }
    for n in out["notes"].as_array().into_iter().flatten() {
        writeln!(stdout, "note: {}", s(n))?;
    }
    let u = &out["usage"];
    writeln!(
        stdout,
        "\n{outcome}: {} model calls, {} input and {} output tokens, {} ms",
        u["modelCalls"], u["inputTokens"], u["outputTokens"], u["elapsedMs"]
    )
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
