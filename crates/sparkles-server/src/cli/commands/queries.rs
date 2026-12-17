//! `sparkles queries`: the stored queries of a database directory (C16): list, show,
//! store, delete and run them.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sparkles::sparql::QueryKind;
use sparkles::sparql::results::{self, SolutionsFormat};
use sparkles::store::StoreOptions;
use sparkles::stored::{Catalog, Change, Definition, ParamType, Parameter};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(clap::Subcommand)]
pub enum QueriesCmd {
    /// List the stored queries
    List {
        #[arg(long)]
        loc: PathBuf,
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
    /// Print a stored query's definition
    Get {
        #[arg(long)]
        loc: PathBuf,
        name: String,
        /// An older version
        #[arg(long)]
        version: Option<u64>,
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
    /// List the kept versions of a stored query
    Versions {
        #[arg(long)]
        loc: PathBuf,
        name: String,
    },
    /// Store a query (a new version when it changes)
    Put {
        #[arg(long)]
        loc: PathBuf,
        name: String,
        /// File with the SPARQL query
        #[arg(
            long,
            visible_alias = "file",
            conflicts_with = "json",
            required_unless_present = "json"
        )]
        query: Option<PathBuf>,
        /// File with the whole definition as JSON (as `PUT /$/queries/{ds}/{name}`)
        #[arg(long)]
        json: Option<PathBuf>,
        /// A parameter: NAME:TYPE or NAME:TYPE=DEFAULT (repeatable). Types: iri, string,
        /// integer, decimal, double, boolean, date, dateTime, literal, term
        #[arg(long, value_name = "NAME:TYPE[=DEFAULT]", conflicts_with = "json")]
        param: Vec<String>,
        #[arg(long, conflicts_with = "json")]
        description: Option<String>,
        /// The result format of runs that ask for none (json, xml, csv, tsv; turtle,
        /// ntriples, jsonld, rdfxml for graphs)
        #[arg(long, conflicts_with = "json")]
        results: Option<String>,
        /// Do not offer the query as an MCP tool
        #[arg(long, conflicts_with = "json")]
        no_mcp: bool,
        /// A message recorded with the version
        #[arg(long)]
        message: Option<String>,
    },
    /// Delete a stored query and its versions
    Delete {
        #[arg(long)]
        loc: PathBuf,
        name: String,
    },
    /// Run a stored query or update (a repeated --set gives a list parameter its values)
    Run {
        #[arg(long)]
        loc: PathBuf,
        name: String,
        /// A parameter value: NAME=VALUE (repeatable)
        #[arg(long = "set", value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// Run an older version
        #[arg(long)]
        version: Option<u64>,
        /// Output format: text, json, xml, csv, tsv (graphs: ttl, nt, jsonld, rdfxml);
        /// the definition's format by default
        #[arg(long)]
        results: Option<String>,
        #[arg(long)]
        timeout: Option<f64>,
    },
}

fn param_type(t: &str) -> Result<ParamType> {
    serde_json::from_value(Value::String(t.to_string())).map_err(|_| {
        anyhow::anyhow!(
            "unknown parameter type '{t}' (iri, string, integer, decimal, double, boolean, date, dateTime, literal, term)"
        )
    })
}

/// `NAME:TYPE[=DEFAULT]`
fn parse_param(s: &str) -> Result<(String, Parameter)> {
    let (name, rest) = s
        .split_once(':')
        .with_context(|| format!("--param {s}: expected NAME:TYPE[=DEFAULT]"))?;
    let (ty, default) = match rest.split_once('=') {
        Some((t, d)) => (t, Some(Value::String(d.to_string()))),
        None => (rest, None),
    };
    Ok((
        name.trim_start_matches(['?', '$']).to_string(),
        Parameter {
            kind: param_type(ty)?,
            description: None,
            default,
            required: None,
            datatype: None,
            language: None,
            allowed: None,
            list: false,
            min_items: None,
            max_items: None,
        },
    ))
}

fn print_params(out: &mut impl Write, def: &Definition) -> Result<()> {
    for (n, p) in &def.parameters {
        let default = p
            .default
            .as_ref()
            .map(|d| match d {
                Value::String(s) => format!(" = {s}"),
                v => format!(" = {v}"),
            })
            .unwrap_or_default();
        let req = if p.is_required() { " (required)" } else { "" };
        writeln!(out, "  ?{n}: {}{default}{req}", p.kind.name())?;
    }
    Ok(())
}

pub fn run(cmd: QueriesCmd, opts: StoreOptions) -> Result<()> {
    let mut out = std::io::stdout().lock();
    match cmd {
        QueriesCmd::List { loc, format } => {
            let c = open_catalog(&loc)?;
            let list = c.list();
            if format == "json" {
                let v: Vec<Value> = list
                    .iter()
                    .map(|(n, s)| {
                        serde_json::json!({"name": n, "definition": s.definition, "version": s.version})
                    })
                    .collect();
                serde_json::to_writer_pretty(&mut out, &v)?;
                writeln!(out)?;
            } else {
                for (n, s) in list {
                    let kind = s
                        .definition
                        .check()
                        .map(|k| format!("{k:?}").to_uppercase())
                        .unwrap_or_else(|_| "INVALID".into());
                    writeln!(
                        out,
                        "{n}  v{}  {kind}  {}",
                        s.version.version,
                        s.definition.description.as_deref().unwrap_or("")
                    )?;
                    print_params(&mut out, &s.definition)?;
                }
            }
        }
        QueriesCmd::Get {
            loc,
            name,
            version,
            format,
        } => {
            let c = open_catalog(&loc)?;
            let s = c
                .get(&name, version)
                .with_context(|| format!("no stored query '{name}'"))?;
            if format == "json" {
                serde_json::to_writer_pretty(
                    &mut out,
                    &serde_json::json!({"name": name, "definition": s.definition, "version": s.version}),
                )?;
                writeln!(out)?;
            } else {
                writeln!(
                    out,
                    "# {name}, version {} of {}{}",
                    s.version.version,
                    s.version.created,
                    s.version
                        .author
                        .as_deref()
                        .map(|a| format!(" by {a}"))
                        .unwrap_or_default()
                )?;
                if let Some(d) = &s.definition.description {
                    writeln!(out, "# {d}")?;
                }
                print_params(&mut out, &s.definition)?;
                writeln!(out, "{}", s.definition.query)?;
            }
        }
        QueriesCmd::Versions { loc, name } => {
            let c = open_catalog(&loc)?;
            for v in c
                .versions(&name)
                .with_context(|| format!("no stored query '{name}'"))?
            {
                writeln!(
                    out,
                    "v{}  {}  {}  {}",
                    v.version,
                    v.created,
                    v.author.as_deref().unwrap_or("-"),
                    v.message.as_deref().unwrap_or("")
                )?;
            }
        }
        QueriesCmd::Put {
            loc,
            name,
            query,
            json,
            param,
            description,
            results,
            no_mcp,
            message,
        } => {
            let def: Definition = match json {
                Some(f) => {
                    let mut j: Value =
                        serde_json::from_slice(crate::cli::common::read_text(&f)?.as_bytes())
                            .with_context(|| format!("{}: not JSON", f.display()))?;
                    if let Some(o) = j.as_object_mut() {
                        for k in ["name", "dataset", "version", "message"] {
                            o.remove(k);
                        }
                        // a GET answer's `kind` is the SPARQL form, as the server's PUT
                        // takes it
                        if let Some(kind) = o.get_mut("kind") {
                            *kind = match kind.as_str() {
                                Some("query" | "SELECT" | "ASK" | "CONSTRUCT" | "DESCRIBE") => {
                                    "query".into()
                                }
                                Some("update" | "UPDATE") => "update".into(),
                                _ => bail!("{}: kind must be \"query\" or \"update\"", f.display()),
                            };
                        }
                    }
                    serde_json::from_value(j).context("invalid definition")?
                }
                None => {
                    let f = query.context("--query or --json is required")?;
                    let text = crate::cli::common::read_text(&f)
                        .with_context(|| format!("reading {}", f.display()))?;
                    Definition {
                        query: text,
                        description,
                        parameters: param
                            .iter()
                            .map(|p| parse_param(p))
                            .collect::<Result<BTreeMap<_, _>>>()?,
                        results,
                        mcp: !no_mcp,
                        questions: Vec::new(),
                        kind: Default::default(),
                        owner: None,
                        visibility: Default::default(),
                    }
                }
            };
            // the store's lock keeps a server from changing the catalog meanwhile
            let ds = open_dataset(&loc, opts)?;
            let author = std::env::var("USER").ok();
            let saved = ds.queries().put(
                &name,
                def,
                Change {
                    author: author.clone(),
                    message,
                    dataset_commit: Some(ds.snapshot().commit),
                    if_version: None,
                },
            )?;
            if saved.changed {
                writeln!(out, "{name}: version {}", saved.stored.version.version)?;
            } else {
                writeln!(
                    out,
                    "{name}: unchanged at version {}",
                    saved.stored.version.version
                )?;
            }
        }
        QueriesCmd::Delete { loc, name } => {
            if !open_dataset(&loc, opts)?.queries().delete(&name, None)? {
                bail!("no stored query '{name}'");
            }
        }
        QueriesCmd::Run {
            loc,
            name,
            set,
            version,
            results: fmt,
            timeout,
        } => {
            if !loc.is_dir() {
                bail!("{} is not a database directory", loc.display());
            }
            let ds = open_dataset(&loc, opts)?;
            let s = ds
                .queries()
                .get(&name, version)
                .with_context(|| format!("no stored query '{name}'"))?;
            // a repeated --set gives a list parameter its values, as a repeated HTTP
            // parameter does
            let mut given: BTreeMap<String, Value> = BTreeMap::new();
            for kv in &set {
                let (k, v) = kv
                    .split_once('=')
                    .with_context(|| format!("--set {kv}: expected NAME=VALUE"))?;
                let v = Value::String(v.to_string());
                match given.entry(k.trim_start_matches(['?', '$']).to_string()) {
                    std::collections::btree_map::Entry::Vacant(e) => {
                        e.insert(v);
                    }
                    std::collections::btree_map::Entry::Occupied(mut e) => match e.get_mut() {
                        Value::Array(a) => a.push(v),
                        prev => {
                            let first = prev.take();
                            *prev = Value::Array(vec![first, v]);
                        }
                    },
                }
            }
            // the run fills in the dataset's query defaults (RDFS on read, the inferred
            // overlay and DESCRIBE), as on the server
            let qopts = sparkles::sparql::QueryOptions {
                timeout: timeout.map(Duration::from_secs_f64),
                ..Default::default()
            };
            if s.definition.kind == sparkles::stored::DefKind::Update {
                let stats =
                    ds.queries()
                        .update_version(&name, Some(s.version.version), &given, &qopts)?;
                writeln!(
                    out,
                    "{} @ {} · inserted {}, deleted {}{}",
                    loc.display(),
                    sparkles::branch::MAIN,
                    stats.inserted,
                    stats.deleted,
                    stats
                        .commit
                        .as_ref()
                        .map(|c| format!(", commit {}", c.commit.seq))
                        .unwrap_or_default()
                )?;
                out.flush()?;
                return Ok(());
            }
            let r = ds
                .queries()
                .run_version(&name, Some(s.version.version), &given, &qopts)?;
            let store = ds.store();
            let fmt = fmt
                .or_else(|| s.definition.results.clone())
                .unwrap_or_else(|| "text".into());
            match r.kind {
                QueryKind::Select | QueryKind::Ask if fmt == "text" => {
                    super::query::print_table(&r, store, &mut out)?
                }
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
                    results::write_graph(
                        &r,
                        f.context("unknown RDF format")?,
                        &store.prefixes(),
                        &mut out,
                    )?;
                }
            }
        }
    }
    out.flush()?;
    Ok(())
}

/// The catalog of `loc`, read without the database's lock, so that `list`, `get` and
/// `versions` work beside a server that has the database open.
fn open_catalog(loc: &Path) -> Result<Catalog> {
    crate::cli::common::require_database(loc)?;
    Ok(Catalog::open(Some(loc))?)
}

/// The dataset of `loc`, set up as the server sets it up. It holds the database's lock,
/// which keeps a server from changing the catalog meanwhile. A `queries.json` that
/// cannot be read is an error, as it is for the commands that only read it.
fn open_dataset(loc: &Path, opts: StoreOptions) -> Result<sparkles::Dataset> {
    let ds = crate::cli::common::open_dataset(loc, opts)?;
    if let Some(e) = ds.queries().error() {
        bail!("{e}");
    }
    Ok(ds)
}
