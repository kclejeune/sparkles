//! `sparkles queries`: the stored queries of a local or remote database (C16): list, show,
//! store, delete and run them.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sparkles::sparql::QueryKind;
use sparkles::sparql::results::{self, SolutionsFormat};
use sparkles::store::StoreOptions;
use sparkles::stored::metric::BY;
use sparkles::stored::{Catalog, Change, Definition, Language, ParamType, Parameter};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(clap::Args)]
pub struct QueriesArgs {
    #[command(subcommand)]
    cmd: QueriesCmd,
    /// The local database directory
    #[arg(long, global=true, conflicts_with_all=["server","dataset","owner","insecure_http"])]
    loc: Option<PathBuf>,
    /// The server base URL
    #[arg(long, global = true)]
    server: Option<String>,
    /// The dataset on the server
    #[arg(long, global = true)]
    dataset: Option<String>,
    /// Select this owner's private definition on the server
    #[arg(long, global = true)]
    owner: Option<String>,
    /// Allow plain HTTP outside localhost
    #[arg(long, global = true)]
    insecure_http: bool,
}

#[derive(clap::Subcommand)]
pub enum QueriesCmd {
    /// List the stored queries
    List {
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
    /// Print a stored query's definition
    Get {
        name: String,
        /// An older version
        #[arg(long)]
        version: Option<u64>,
        /// text or json
        #[arg(long, default_value = "text", value_parser = crate::cli::report::text_or_json)]
        format: String,
    },
    /// List the kept versions of a stored query
    Versions { name: String },
    /// Store a query (a new version when it changes)
    Put {
        name: String,
        /// File with the SPARQL query, or with --graphql the GraphQL document
        #[arg(
            long,
            visible_alias = "file",
            conflicts_with = "json",
            required_unless_present = "json"
        )]
        query: Option<PathBuf>,
        /// File with the whole definition as JSON (as `PUT /api/v1/datasets/{ds}/stored-queries/{name}`)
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
        /// The file is a GraphQL document, checked against the installed GraphQL schema
        #[arg(long, conflicts_with_all = ["json", "param", "results"])]
        graphql: bool,
        /// GraphQL: the operation to run, when the document has several
        #[arg(long, requires = "graphql")]
        operation: Option<String>,
        /// A message recorded with the version
        #[arg(long)]
        message: Option<String>,
    },
    /// Delete a stored query and its versions
    Delete { name: String },
    /// Run a stored query or update (a repeated --set gives a list parameter its values)
    Run {
        name: String,
        /// A parameter value: NAME=VALUE (repeatable)
        #[arg(long = "set", value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// A dimension to group a metric by (repeatable, or separated by commas)
        #[arg(long, value_name = "DIMENSION", value_delimiter = ',')]
        by: Vec<String>,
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

pub fn run(args: QueriesArgs, opts: StoreOptions) -> Result<()> {
    let QueriesArgs {
        cmd,
        loc,
        server,
        dataset,
        owner,
        insecure_http,
    } = args;
    if loc.is_none() && server.is_none() {
        bail!("give --loc DIR or --server URL and --dataset NAME");
    }
    let remote = |action: &str,
                  name: Option<&str>,
                  version: Option<u64>,
                  body: Option<Value>,
                  format: Option<&str>,
                  timeout: Option<f64>| {
        let target = RemoteTarget {
            server: server.as_deref(),
            dataset: dataset.as_deref(),
            owner: owner.as_deref(),
            insecure_http,
        };
        target.send(action, name, version, body, format, timeout)
    };
    let mut out = std::io::stdout().lock();
    match cmd {
        QueriesCmd::List { format } => {
            let Some(loc) = loc else {
                return remote("list", None, None, None, Some(&format), None);
            };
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
            name,
            version,
            format,
        } => {
            let Some(loc) = loc else {
                return remote("get", Some(&name), version, None, Some(&format), None);
            };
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
        QueriesCmd::Versions { name } => {
            let Some(loc) = loc else {
                return remote("versions", Some(&name), None, None, None, None);
            };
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
            name,
            query,
            json,
            param,
            description,
            results,
            no_mcp,
            graphql,
            operation,
            message,
        } => {
            let mut explicit_visibility = false;
            let def: Definition = match json {
                Some(f) => {
                    let mut j: Value =
                        serde_json::from_slice(crate::cli::common::read_text(&f)?.as_bytes())
                            .with_context(|| format!("{}: not JSON", f.display()))?;
                    if let Some(o) = j.as_object_mut() {
                        explicit_visibility = o.contains_key("visibility");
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
                        language: if graphql {
                            Language::Graphql
                        } else {
                            Language::Sparql
                        },
                        operation_name: operation,
                        kind: Default::default(),
                        owner: None,
                        visibility: Default::default(),
                        preconditions: Vec::new(),
                        review: false,
                        metric: None,
                    }
                }
            };
            let Some(loc) = loc else {
                // Definition skips dataset visibility on serialization. Keep an
                // explicit publication distinct from an ordinary edit.
                let mut body = serde_json::to_value(&def)?;
                if explicit_visibility {
                    body["visibility"] = serde_json::to_value(def.visibility)?;
                }
                if let Some(m) = message {
                    body["message"] = Value::String(m);
                }
                return remote("put", Some(&name), None, Some(body), None, None);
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
        QueriesCmd::Delete { name } => {
            let Some(loc) = loc else {
                return remote("delete", Some(&name), None, None, None, None);
            };
            if !open_dataset(&loc, opts)?.queries().delete(&name, None)? {
                bail!("no stored query '{name}'");
            }
        }
        QueriesCmd::Run {
            name,
            set,
            by,
            version,
            results: fmt,
            timeout,
        } => {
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
            let duration = timeout
                .map(Duration::try_from_secs_f64)
                .transpose()
                .context("invalid timeout")?;
            let Some(loc) = loc else {
                if !by.is_empty() {
                    given.insert(BY.into(), serde_json::json!(by));
                }
                return remote(
                    "run",
                    Some(&name),
                    version,
                    Some(serde_json::to_value(given)?),
                    fmt.as_deref(),
                    timeout,
                );
            };
            if !loc.is_dir() {
                bail!("{} is not a database directory", loc.display());
            }
            let ds = open_dataset(&loc, opts)?;
            let s = ds
                .queries()
                .get(&name, version)
                .with_context(|| format!("no stored query '{name}'"))?;
            if s.definition.metric.is_none() && !by.is_empty() {
                bail!("--by groups a metric, and '{name}' has none");
            }
            // the run fills in the dataset's query defaults (RDFS on read, the inferred
            // overlay and DESCRIBE), as on the server
            let qopts = sparkles::sparql::QueryOptions {
                timeout: duration,
                ..Default::default()
            };
            if s.definition.metric.is_some() {
                if let Some(f) = fmt.as_deref().filter(|f| *f != "json") {
                    bail!("a metric answers json, not {f}");
                }
                let answer = ds.queries().metric(&name, version, &by, &given, &qopts)?;
                serde_json::to_writer_pretty(&mut out, &answer.json)?;
                writeln!(out)?;
                out.flush()?;
                return Ok(());
            }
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
            if s.definition.is_graphql() {
                return run_graphql(&ds, &name, &s, given, qopts, &mut out);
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

/// Run a stored GraphQL query and print its JSON response. A response with errors is an
/// error of the command after it is printed.
#[cfg(feature = "graphql")]
fn run_graphql(
    ds: &sparkles::Dataset,
    name: &str,
    s: &sparkles::stored::Stored,
    given: BTreeMap<String, Value>,
    query: sparkles::sparql::QueryOptions,
    out: &mut impl Write,
) -> Result<()> {
    let schema = ds
        .graphql()
        .compiled()?
        .context("no GraphQL schema is installed")?;
    let variables = schema
        .stored_variables(name, &s.definition, given)
        .map_err(|e| anyhow::anyhow!(e.message))?;
    let r = ds.graphql().run_stored(
        name,
        Some(s.version.version),
        variables,
        &sparkles::handles::graphql::Options {
            query,
            ..Default::default()
        },
    )?;
    serde_json::to_writer_pretty(&mut *out, &r.body)?;
    writeln!(out)?;
    out.flush()?;
    if let Some(e) = r.body["errors"][0]["message"].as_str() {
        bail!("the GraphQL response has errors: {e}");
    }
    Ok(())
}

#[cfg(not(feature = "graphql"))]
fn run_graphql(
    _ds: &sparkles::Dataset,
    name: &str,
    _s: &sparkles::stored::Stored,
    _given: BTreeMap<String, Value>,
    _query: sparkles::sparql::QueryOptions,
    _out: &mut impl Write,
) -> Result<()> {
    bail!("'{name}' is a stored GraphQL query, and this build has no GraphQL adapter")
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

struct RemoteTarget<'a> {
    server: Option<&'a str>,
    dataset: Option<&'a str>,
    owner: Option<&'a str>,
    insecure_http: bool,
}

impl RemoteTarget<'_> {
    #[cfg(feature = "auth")]
    fn send(
        &self,
        action: &str,
        name: Option<&str>,
        version: Option<u64>,
        body: Option<Value>,
        format: Option<&str>,
        timeout: Option<f64>,
    ) -> Result<()> {
        use crate::remote::JsonBody;
        use reqwest::Method;
        let (remote, ds) =
            crate::cli::common::open_remote_dataset(self.server, self.dataset, self.insecure_http)?;
        let segment = |s: &str| -> Result<String> {
            if matches!(s, "" | "." | "..") || s.contains('/') {
                bail!("invalid dataset or query name");
            }
            Ok(form_urlencoded::byte_serialize(s.as_bytes())
                .collect::<String>()
                .replace('+', "%20"))
        };
        let method = match action {
            "put" => Method::PUT,
            "delete" => Method::DELETE,
            "run" => Method::POST,
            _ => Method::GET,
        };
        let mut path = format!("/api/v1/datasets/{}/stored-queries", segment(ds)?);
        if let Some(n) = name {
            path.push('/');
            path.push_str(&segment(n)?);
        }
        if action == "versions" {
            path.push_str("/versions");
        } else if action == "run" {
            path.push_str("/run");
        }
        let mut params = form_urlencoded::Serializer::new(String::new());
        if let Some(v) = version {
            params.append_pair("version", &v.to_string());
        }
        if let Some(owner) = self.owner {
            if action == "list" {
                bail!("the server lists all definitions visible to the caller");
            }
            if action != "run" {
                params.append_pair("owner", owner);
            }
        }
        if action == "run" {
            if let Some(f) = format {
                params.append_pair("format", f);
            }
            if let Some(seconds) = timeout {
                params.append_pair("timeout", &seconds.to_string());
            }
        }
        let params = params.finish();
        if !params.is_empty() {
            path.push('?');
            path.push_str(&params);
        }
        let mut req = remote.req(method, &path);
        if action == "run"
            && let Some(owner) = self.owner
        {
            req = req.header("Sparkles-Query-Owner", owner);
        }
        if let Some(mut b) = body {
            if action == "put" && b.get("visibility").is_none() {
                if self.owner.is_some() {
                    b["visibility"] = "private".into();
                } else {
                    // An unqualified name can also resolve to the caller's own
                    // private definition. Pin the version whose visibility we use.
                    let current = remote.req(Method::GET, &path).send()?;
                    if current.status() == reqwest::StatusCode::NOT_FOUND {
                        req = req.header(reqwest::header::IF_NONE_MATCH, "*");
                    } else {
                        let current = remote.check(Ok(current), Some(ds))?;
                        let etag = current
                            .headers()
                            .get(reqwest::header::ETAG)
                            .context("stored query has no version tag")?
                            .clone();
                        req = req.header(reqwest::header::IF_MATCH, etag);
                        if let Some(visibility) = current.json_value()?.get("visibility") {
                            b["visibility"] = visibility.clone();
                        }
                    }
                }
            }
            req = req
                .header("Content-Type", "application/json")
                .body(b.to_string());
        }
        let mut response = remote.check(req.send(), Some(ds))?;
        let mut out = std::io::stdout().lock();
        if action == "run" {
            std::io::copy(&mut response, &mut out)?;
        } else if action != "delete" {
            let result = response.json_value()?;
            match (action, format) {
                ("get", Some("text")) => writeln!(
                    out,
                    "{}",
                    result["query"].as_str().context("missing query")?
                )?,
                ("list", Some("text")) => {
                    let sparql = result["queries"].as_array().context("missing query list")?;
                    let graphql = result["graphql"].as_array();
                    for item in sparql.iter().chain(graphql.into_iter().flatten()) {
                        writeln!(
                            out,
                            "{}  v{}  {}  {}",
                            item["name"].as_str().unwrap_or_default(),
                            item["version"]["version"],
                            item["kind"].as_str().unwrap_or("GRAPHQL"),
                            item["description"].as_str().unwrap_or_default()
                        )?;
                    }
                }
                _ => writeln!(out, "{}", serde_json::to_string_pretty(&result)?)?,
            }
        }
        out.flush()?;
        Ok(())
    }

    #[cfg(not(feature = "auth"))]
    fn send(
        &self,
        _action: &str,
        _name: Option<&str>,
        _version: Option<u64>,
        _body: Option<Value>,
        _format: Option<&str>,
        _timeout: Option<f64>,
    ) -> Result<()> {
        let _ = (self.server, self.dataset, self.owner, self.insecure_http);
        bail!("give --loc or build with auth for --server")
    }
}
