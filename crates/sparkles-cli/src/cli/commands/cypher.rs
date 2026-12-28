//! `sparkles cypher`: run a read-only openCypher query against a database or a server's
//! dataset, or print the SPARQL query it compiles to.

use super::branch;
use crate::cli::common;
use crate::cli::report;
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value as J, json};
use sparkles::handles::cypher::{CypherError, Format, Mode, MultiValued, Notification, Options};
use sparkles::sparql::QueryOptions;
use sparkles::store::StoreOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

#[derive(clap::Args)]
pub struct CypherArgs {
    /// Database directory
    #[arg(long)]
    loc: Option<PathBuf>,
    /// File containing the query
    #[arg(long, visible_alias = "query", conflicts_with = "text")]
    file: Option<PathBuf>,
    /// A parameter of the query as NAME=JSON (repeatable)
    #[arg(long = "param", value_name = "NAME=JSON", value_parser = parameter)]
    params: Vec<(String, J)>,
    /// Print the SPARQL query that the Cypher query compiles to, without running it
    #[arg(long, conflicts_with = "results")]
    sparql: bool,
    /// Output format: tsv, csv, json (nodes and relationships with their properties),
    /// srj, xml or sparkles. EXPLAIN and PROFILE print JSON
    #[arg(long, default_value = "tsv", value_parser = format)]
    results: Format,
    /// Languages of strings in order of preference, such as en,de
    #[arg(long, value_delimiter = ',')]
    languages: Vec<String>,
    /// What a property with several values gives: first (the least) or error
    #[arg(long, value_parser = ["first", "error"])]
    multi_valued: Option<String>,
    /// The namespace of names without a prefix
    #[arg(long, value_name = "IRI")]
    namespace: Option<String>,
    /// Refuse a query whose answer could differ from openCypher's
    #[arg(long)]
    strict: bool,
    /// Query a past state: N, commit:N, time:<RFC 3339>, snapshot:NAME
    #[arg(long)]
    at: Option<String>,
    #[arg(long)]
    timeout: Option<f64>,
    /// Budget for the estimated memory of intermediate results, in MiB (0: unlimited)
    #[arg(long, default_value_t = 0)]
    memory_mb: u64,
    /// Budget for the rows of the answer
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    max_rows: Option<u64>,
    /// Budget for the rows that every operator produces
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    max_rows_produced: Option<u64>,
    /// The query (if --file is not given)
    text: Option<String>,
    /// A server to ask instead of a local database (with --dataset)
    #[arg(long, env = "SPARKLES_SERVER")]
    server: Option<String>,
    /// The dataset on --server
    #[arg(long)]
    dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long)]
    insecure_http: bool,
}

fn parameter(s: &str) -> Result<(String, J), String> {
    let (name, value) = s
        .split_once('=')
        .filter(|(name, _)| !name.is_empty())
        .ok_or("give the parameter as NAME=JSON")?;
    let value = serde_json::from_str(value)
        .map_err(|e| format!("the value of {name} is not JSON (quote a string twice): {e}"))?;
    Ok((name.to_string(), value))
}

fn format(s: &str) -> Result<Format, String> {
    Format::from_name(s)
        .ok_or_else(|| "the formats are tsv, csv, json, srj, xml and sparkles".to_string())
}

/// The engine's errors keep their type, which sets the exit status.
fn failed(e: CypherError) -> anyhow::Error {
    match e {
        CypherError::Engine(e) => e.into(),
        CypherError::Query(d) => {
            let code = d.code.as_str();
            anyhow::anyhow!("{code}: {}", CypherError::Query(d))
        }
    }
}

fn notify(notes: &[Notification]) {
    for n in notes {
        match n.position {
            Some(p) => eprintln!(
                "{}: {} (line {}, column {})",
                n.code, n.message, p.line, p.column
            ),
            None => eprintln!("{}: {}", n.code, n.message),
        }
    }
}

pub fn run(args: CypherArgs, opts: StoreOptions, branch_name: Option<&str>) -> Result<()> {
    let text = match (&args.file, &args.text) {
        (Some(f), _) => common::read_text(f)?,
        (None, Some(t)) => t.clone(),
        (None, None) => bail!("no query given"),
    };
    let mut parameters = Map::new();
    for (name, value) in &args.params {
        if parameters.insert(name.clone(), value.clone()).is_some() {
            bail!("--param {name} is given twice");
        }
    }
    match &args.loc {
        Some(loc) => {
            common::require_database(loc)?;
            local(loc, &args, &text, &parameters, opts)
        }
        None => remote(&args, &text, parameters, branch_name),
    }
}

fn local(
    loc: &std::path::Path,
    args: &CypherArgs,
    text: &str,
    parameters: &Map<String, J>,
    opts: StoreOptions,
) -> Result<()> {
    let (ds, _main) = branch::open_query_db(loc, opts)?.into_dataset();
    let options = Options {
        query: QueryOptions {
            timeout: args
                .timeout
                .map(Duration::try_from_secs_f64)
                .transpose()
                .context("--timeout")?,
            max_memory_bytes: (args.memory_mb > 0).then(|| args.memory_mb.saturating_mul(1 << 20)),
            max_rows: args
                .max_rows
                .map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
            max_rows_produced: args.max_rows_produced,
            ..ds.query_options()
        },
        languages: (!args.languages.is_empty()).then(|| args.languages.clone()),
        multi_valued: args.multi_valued.as_deref().and_then(MultiValued::parse),
        namespace: args.namespace.clone(),
        strict: args.strict,
        ..Default::default()
    };
    for l in &args.languages {
        sparkles::handles::cypher::check_language(l).map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    if let Some(n) = &args.namespace {
        sparkles::handles::cypher::check_namespace(n).map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    let at = args.at.as_deref().map(str::parse).transpose()?;
    let prepared = ds
        .cypher()
        .prepare(text, parameters, at.as_ref(), &options)
        .map_err(failed)?;
    if args.sparql {
        notify(prepared.notifications());
        let sparql = prepared.sparql();
        return report::read_stdout(|out| Ok(writeln!(out, "{sparql}")?));
    }
    let compile_ms = prepared.compile_ms;
    let mode = prepared.mode;
    if mode == Mode::Explain {
        let explained = prepared.explain().map_err(failed)?;
        return report::read_stdout(|out| {
            explained.write(&mut *out).map_err(failed)?;
            Ok(writeln!(out)?)
        });
    }
    let profile = mode == Mode::Profile;
    let format = match args.results {
        Format::Sparql(_) if profile => Format::Json,
        f => f,
    };
    let mut cursor = match format {
        Format::Json => prepared.open(),
        Format::Sparkles | Format::Sparql(_) => prepared.open_terms(),
    }
    .map_err(failed)?;
    report::read_stdout(|out| {
        cursor
            .write(&mut *out, format, profile, |c| {
                json!({"timing": {
                    "compileMs": compile_ms,
                    "execMs": c.exec_ms(),
                    "totalMs": compile_ms + c.exec_ms(),
                }})
            })
            .map_err(failed)?;
        if !matches!(args.results, Format::Sparql(_)) || profile {
            writeln!(out)?;
        }
        Ok(())
    })?;
    if matches!(format, Format::Sparql(_)) {
        // the rows can add notifications, and these formats have no place for them
        notify(cursor.notifications());
    }
    Ok(())
}

#[cfg(feature = "auth")]
fn remote(
    args: &CypherArgs,
    text: &str,
    parameters: Map<String, J>,
    branch_name: Option<&str>,
) -> Result<()> {
    use crate::remote::{JsonBody, Remote};
    let Some(dataset) = args.dataset.as_deref() else {
        bail!("give --loc (a local database) or --server URL --dataset NAME");
    };
    let dataset = crate::cli::target::qualified_dataset(dataset, branch_name, "cypher")?;
    let r = Remote::open(args.server.as_deref(), args.insecure_http)?;
    let text = if args.sparql {
        format!("EXPLAIN {}", without_mode(text))
    } else {
        text.to_string()
    };
    let mut body = Map::new();
    body.insert("query".into(), text.into());
    body.insert("parameters".into(), parameters.into());
    let mut set = |k: &str, v: Option<J>| {
        if let Some(v) = v {
            body.insert(k.into(), v);
        }
    };
    set(
        "languages",
        (!args.languages.is_empty()).then(|| args.languages.join(",").into()),
    );
    set("multi-valued", args.multi_valued.clone().map(J::from));
    set("namespace", args.namespace.clone().map(J::from));
    set("strict", args.strict.then_some(J::Bool(true)));
    set("at", args.at.clone().map(J::from));
    set("timeout", args.timeout.map(J::from));
    set(
        "memory-mb",
        (args.memory_mb > 0).then(|| args.memory_mb.into()),
    );
    set("max-rows", args.max_rows.map(J::from));
    set("max-rows-produced", args.max_rows_produced.map(J::from));
    let path = format!(
        "/api/v1/datasets/{}/cypher",
        common::percent_encode(&dataset)
    );
    let req = r
        .req(reqwest::Method::POST, &path)
        .header("content-type", "application/json")
        .header("accept", args.results.media_type())
        .body(J::Object(body).to_string());
    let mut answer = r.check(req.send(), Some(&dataset))?;
    if args.sparql {
        let j = answer.json_value()?;
        let sparql = j["sparql"]
            .as_str()
            .context("the server's answer has no SPARQL query")?;
        return report::read_stdout(|out| Ok(writeln!(out, "{sparql}")?));
    }
    let json = answer
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.contains("json"));
    report::read_stdout(|out| {
        answer
            .copy_to(out)
            .context("query interrupted, stdout may contain partial output")?;
        if json {
            writeln!(out)?;
        }
        Ok(())
    })
}

/// The query without a leading `EXPLAIN` or `PROFILE`.
#[cfg(feature = "auth")]
fn without_mode(text: &str) -> &str {
    let t = text.trim_start();
    for word in ["EXPLAIN", "PROFILE"] {
        if let Some(rest) = t.get(word.len()..)
            && t[..word.len()].eq_ignore_ascii_case(word)
            && rest.starts_with(char::is_whitespace)
        {
            return rest;
        }
    }
    t
}

#[cfg(not(feature = "auth"))]
fn remote(
    args: &CypherArgs,
    _text: &str,
    _parameters: Map<String, J>,
    _branch_name: Option<&str>,
) -> Result<()> {
    if args.server.is_none() && args.dataset.is_none() {
        bail!("give --loc (a local database)");
    }
    common::remote_unavailable()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parameter_is_a_name_and_a_json_value() {
        assert_eq!(parameter("n=1").unwrap(), ("n".into(), json!(1)));
        assert_eq!(
            parameter(r#"q={"a": "x=y"}"#).unwrap(),
            ("q".into(), json!({"a": "x=y"}))
        );
        assert!(parameter("n").is_err());
        assert!(parameter("=1").is_err());
        assert!(parameter("n=Alice").unwrap_err().contains("not JSON"));
    }

    #[cfg(feature = "auth")]
    #[test]
    fn a_translation_replaces_the_mode_of_the_query() {
        assert_eq!(without_mode(" explain RETURN 1").trim(), "RETURN 1");
        assert_eq!(without_mode("PROFILE\nRETURN 1").trim(), "RETURN 1");
        assert_eq!(without_mode("RETURN 1"), "RETURN 1");
        assert_eq!(without_mode("é"), "é");
    }
}
