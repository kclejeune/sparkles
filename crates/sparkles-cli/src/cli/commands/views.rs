//! `sparkles views`: the incremental views of a local database directory or of a
//! server (spec F13 §2.4), and `sparkles query --live`, which follows a live query on a
//! server.

use crate::cli::progress::{Bar, QuietArg};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Value as J, json};
use sparkles::incr::ViewDef;
use sparkles::incr::views::ViewMode;
use sparkles::store::StoreOptions;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Args, Debug)]
pub struct ViewsArgs {
    #[command(subcommand)]
    pub cmd: ViewsCmd,
    /// Database directory
    #[arg(long, global = true)]
    pub loc: Option<PathBuf>,
    /// text or json
    #[arg(long, global = true, default_value = "text", value_parser = crate::cli::report::text_or_json)]
    pub format: String,
    /// A server to ask instead of a local database (with --dataset); changing views
    /// there needs admin on the dataset
    #[arg(long, global = true, env = "SPARKLES_SERVER")]
    pub server: Option<String>,
    /// The dataset on --server
    #[arg(long, global = true)]
    pub dataset: Option<String>,
    /// Allow plain http to a --server other than localhost
    #[arg(long, global = true)]
    pub insecure_http: bool,
}

#[derive(Subcommand, Debug)]
pub enum ViewsCmd {
    /// List the views with their state
    List,
    /// Show a view with its state and plan
    Get { name: String },
    /// Define or replace a view from a query, or from a JSON definition with --def
    Put {
        name: String,
        /// The query (or use --query-file or --def)
        query: Option<String>,
        /// A file holding the query
        #[arg(
            long,
            visible_alias = "file",
            value_name = "FILE",
            conflicts_with = "query"
        )]
        query_file: Option<PathBuf>,
        /// A file holding the view's JSON definition
        #[arg(long, value_name = "FILE", conflicts_with_all = ["query", "query_file"])]
        def: Option<PathBuf>,
        /// The user whose view of the dataset the query reads
        #[arg(long)]
        principal: Option<String>,
        /// Keep the result of a CONSTRUCT query as the triples of a named graph
        #[arg(long, conflicts_with = "def")]
        as_graph: bool,
        /// The graph of --as-graph (default: urn:x-sparkles:view:NAME)
        #[arg(long, value_name = "IRI", requires = "as_graph")]
        graph: Option<String>,
        /// Release the graph of --as-graph to whoever may read it, which a server whose
        /// policy restricts reads requires
        #[arg(long, requires = "as_graph")]
        declassify: bool,
        /// Wait this many seconds for the first evaluation (local databases)
        #[arg(long, default_value_t = 600.0)]
        wait: f64,
        #[command(flatten)]
        quiet: QuietArg,
    },
    /// Remove a view and its state
    Delete {
        name: String,
        /// Also delete the triples a graph view wrote, on every branch
        #[arg(long)]
        drop_graph: bool,
    },
    /// Evaluate a view again from scratch
    Rebuild {
        name: String,
        #[command(flatten)]
        quiet: QuietArg,
    },
    /// List the output graphs of views and those marked as undeclassified
    Graphs,
    /// Remove the mark of a graph that a view wrote without declassify, so that readers
    /// of a policy that restricts reads see it
    Declassify {
        /// The graph's IRI
        graph: String,
    },
    /// Show the plan a query would have as a view, with each operator's mode
    Explain {
        /// The query (or use --query-file)
        query: Option<String>,
        #[arg(
            long,
            visible_alias = "file",
            value_name = "FILE",
            conflicts_with = "query"
        )]
        query_file: Option<PathBuf>,
    },
}

fn query_text(q: &Option<String>, f: &Option<PathBuf>) -> Result<String> {
    match (q, f) {
        (Some(q), _) => Ok(q.clone()),
        (None, Some(f)) => crate::cli::common::read_text(f),
        (None, None) => bail!("give the query, or --query-file FILE"),
    }
}

fn definition(cmd: &ViewsCmd) -> Result<Option<ViewDef>> {
    let ViewsCmd::Put {
        query,
        query_file,
        def,
        principal,
        as_graph,
        graph,
        declassify,
        ..
    } = cmd
    else {
        return Ok(None);
    };
    let mut d: ViewDef = match def {
        Some(f) => serde_json::from_str(&crate::cli::common::read_text(f)?)
            .with_context(|| format!("{}: not a view definition", f.display()))?,
        None => ViewDef::table(query_text(query, query_file)?),
    };
    if *as_graph {
        d.mode = Some(ViewMode::Graph);
        d.graph = graph.clone();
        d.declassify = declassify.then_some(true);
    }
    if principal.is_some() {
        d.principal = principal.clone();
    }
    Ok(Some(d))
}

pub fn run(a: ViewsArgs, opts: StoreOptions) -> Result<()> {
    let out = match &a.loc {
        Some(loc) => local(loc, &a, opts)?,
        None => remote(&a)?,
    };
    print(&out, &a.format)
}

/// Wait until view `name` has been evaluated. An evaluation does not know how much of its
/// work is done, so the bar shows the phase alone.
fn wait_built(
    views: &sparkles::handles::Views,
    name: &str,
    timeout: Duration,
    quiet: QuietArg,
) -> Result<sparkles::incr::ViewInfo> {
    let bar = Bar::new(quiet.quiet);
    bar.report(0.0, "evaluating the view");
    let view = views.wait_built(name, timeout)?;
    bar.finish();
    Ok(view)
}

fn local(loc: &std::path::Path, a: &ViewsArgs, opts: StoreOptions) -> Result<J> {
    let ds = crate::cli::common::open_dataset(loc, opts)?;
    let views = ds.views();
    // the views attach and recover on the views' thread: report them once they have
    views.settle(Duration::from_secs(60));
    Ok(match &a.cmd {
        ViewsCmd::List => json!({ "views": views.list() }),
        ViewsCmd::Get { name } => {
            serde_json::to_value(views.get(name).with_context(|| format!("no view {name}"))?)?
        }
        ViewsCmd::Put {
            name, wait, quiet, ..
        } => {
            let def = definition(&a.cmd)?.expect("a put");
            views.put(name, def)?;
            let timeout = Duration::from_secs_f64(wait.max(0.0));
            serde_json::to_value(wait_built(&views, name, timeout, *quiet)?)?
        }
        ViewsCmd::Delete { name, drop_graph } => {
            if !views.delete_with(name, *drop_graph)? {
                bail!("no view {name}");
            }
            json!({ "deleted": name })
        }
        ViewsCmd::Rebuild { name, quiet } => {
            views.rebuild(name)?;
            serde_json::to_value(wait_built(&views, name, Duration::from_secs(3600), *quiet)?)?
        }
        ViewsCmd::Graphs => json!({ "graphs": views.graphs()? }),
        ViewsCmd::Declassify { graph } => {
            if !views.declassify_graph(graph)? {
                bail!("graph <{graph}> is not marked");
            }
            json!({ "declassified": graph })
        }
        ViewsCmd::Explain { query, query_file } => {
            let (kind, plan) = views.explain(&query_text(query, query_file)?)?;
            json!({ "kind": kind, "plan": plan })
        }
    })
}

#[cfg(feature = "auth")]
fn remote(a: &ViewsArgs) -> Result<J> {
    use crate::cli::common::{send_remote_json, send_remote_request};
    use crate::remote::Remote;
    use reqwest::Method;
    let Some(ds) = a.dataset.as_deref() else {
        bail!("give --loc (a local database) or --server URL --dataset NAME");
    };
    let r = Remote::open(a.server.as_deref(), a.insecure_http)?;
    let enc = |s: &str| -> String { form_urlencoded::byte_serialize(s.as_bytes()).collect() };
    let base = format!("/api/v1/datasets/{}/views", enc(ds));
    match &a.cmd {
        ViewsCmd::List => send_remote_json(&r, Method::GET, &base, Some(ds), None),
        ViewsCmd::Get { name } => send_remote_json(
            &r,
            Method::GET,
            &format!("{base}/{}", enc(name)),
            Some(ds),
            None,
        ),
        ViewsCmd::Put { name, .. } => {
            let def = definition(&a.cmd)?.expect("a put");
            let body = serde_json::to_value(&def)?;
            send_remote_json(
                &r,
                Method::PUT,
                &format!("{base}/{}", enc(name)),
                Some(ds),
                Some(&body),
            )
        }
        ViewsCmd::Delete { name, drop_graph } => {
            let drop = if *drop_graph { "?dropGraph=true" } else { "" };
            send_remote_request(
                &r,
                Method::DELETE,
                &format!("{base}/{}{drop}", enc(name)),
                Some(ds),
                None,
            )?;
            Ok(json!({ "deleted": name }))
        }
        ViewsCmd::Rebuild { name, .. } => send_remote_json(
            &r,
            Method::POST,
            &format!("{base}/{}/rebuild", enc(name)),
            Some(ds),
            None,
        ),
        ViewsCmd::Graphs => {
            let path = format!("/api/v1/datasets/{}/view-graphs", enc(ds));
            send_remote_json(&r, Method::GET, &path, Some(ds), None)
        }
        ViewsCmd::Declassify { graph } => {
            let path = format!("/api/v1/datasets/{}/view-graphs/declassify", enc(ds));
            let body = json!({ "graph": graph });
            send_remote_json(&r, Method::POST, &path, Some(ds), Some(&body))?;
            Ok(json!({ "declassified": graph }))
        }
        ViewsCmd::Explain { .. } => {
            bail!(
                "views explain runs on a local database (--loc); a server shows a view's plan in views get"
            )
        }
    }
}

#[cfg(not(feature = "auth"))]
fn remote(_: &ViewsArgs) -> Result<J> {
    crate::cli::common::remote_unavailable()
}

fn state_text(v: &J) -> String {
    match v["state"].as_str().unwrap_or("?") {
        "behind" => format!("behind {} commits", v["commits"]),
        "suspended" => format!("suspended: {}", v["reason"].as_str().unwrap_or("")),
        "failed" => format!("failed: {}", v["error"].as_str().unwrap_or("")),
        s => s.to_string(),
    }
}

/// How the view is kept: `incremental`, or `recompute (why)`.
fn evaluation_text(v: &J) -> String {
    match (v["evaluation"].as_str(), v["evaluationReason"].as_str()) {
        (Some(m), Some(why)) => format!("{m} ({why})"),
        (Some(m), None) => m.to_string(),
        (None, _) => "-".to_string(),
    }
}

fn plan_text(p: &J, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    let mode = p["mode"].as_str().unwrap_or("");
    out.push_str(&format!(
        "{pad}{} [{mode}] {}\n",
        p["operator"].as_str().unwrap_or("?"),
        p["detail"].as_str().unwrap_or("")
    ));
    for c in p["children"].as_array().into_iter().flatten() {
        plan_text(c, depth + 1, out);
    }
}

fn print(out: &J, format: &str) -> Result<()> {
    if format == "json" {
        println!("{}", serde_json::to_string_pretty(out)?);
        return Ok(());
    }
    if let Some(views) = out["views"].as_array() {
        if views.is_empty() {
            println!("no views");
        }
        for v in views {
            println!(
                "{}  {}  {}  {} rows  {}",
                v["name"].as_str().unwrap_or("?"),
                state_text(v),
                evaluation_text(v),
                v["rows"],
                sparkles::error::human_bytes(v["stateBytes"].as_u64().unwrap_or(0))
            );
        }
        return Ok(());
    }
    if let Some(graphs) = out["graphs"].as_array() {
        if graphs.is_empty() {
            println!("no view graphs");
        }
        for g in graphs {
            println!(
                "{}  {}{}",
                g["graph"].as_str().unwrap_or("?"),
                g["view"]
                    .as_str()
                    .map_or("no view".into(), |v| format!("view {v}")),
                if g["undeclassified"] == true {
                    "  undeclassified"
                } else {
                    ""
                }
            );
        }
        return Ok(());
    }
    if let Some(g) = out["declassified"].as_str() {
        println!("declassified graph <{g}>");
        return Ok(());
    }
    if let Some(d) = out["deleted"].as_str() {
        println!("deleted view {d}");
        return Ok(());
    }
    if out.get("definition").is_some() {
        println!(
            "{}: {}, {}, {} rows at commit {}, {} passes ({} skipped)",
            out["name"].as_str().unwrap_or("?"),
            state_text(out),
            evaluation_text(out),
            out["rows"],
            out["commit"],
            out["passes"],
            out["skipped"]
        );
    } else if let Some(t) = out["task"].as_str() {
        println!(
            "rebuilding {} in task {t}",
            out["name"].as_str().unwrap_or("?")
        );
    }
    if out["plan"].is_object() {
        let mut s = String::new();
        plan_text(&out["plan"], 0, &mut s);
        print!("{s}");
    }
    Ok(())
}

// ----------------------------------------------------------- query --live ----

/// A term of the SPARQL JSON results form in N-Triples form.
#[cfg(feature = "auth")]
fn term_text(t: &J) -> String {
    use oxrdf::{BaseDirection, BlankNodeRef, Literal, NamedNode, NamedNodeRef};
    let v = &t["value"];
    let text = v.as_str().unwrap_or("");
    match t["type"].as_str() {
        None => "UNDEF".into(),
        Some("uri") => NamedNodeRef::new_unchecked(text).to_string(),
        Some("bnode") => BlankNodeRef::new_unchecked(text).to_string(),
        Some("triple") => format!(
            "<<( {} {} {} )>>",
            term_text(&v["subject"]),
            term_text(&v["predicate"]),
            term_text(&v["object"])
        ),
        Some(_) => match (t["xml:lang"].as_str(), t["its:dir"].as_str()) {
            (Some(lang), Some(dir)) => {
                let dir = if dir == "rtl" {
                    BaseDirection::Rtl
                } else {
                    BaseDirection::Ltr
                };
                Literal::new_directional_language_tagged_literal_unchecked(text, lang, dir)
            }
            (Some(lang), None) => Literal::new_language_tagged_literal_unchecked(text, lang),
            (None, _) => match t["datatype"].as_str() {
                Some(d) => Literal::new_typed_literal(text, NamedNode::new_unchecked(d)),
                None => Literal::new_simple_literal(text),
            },
        }
        .to_string(),
    }
}

#[cfg(feature = "auth")]
fn row_text(r: &J) -> String {
    let cells: Vec<String> = r["values"]
        .as_array()
        .into_iter()
        .flatten()
        .map(term_text)
        .collect();
    let n = r["count"].as_u64().filter(|&n| n != 1);
    let mut text = match n {
        Some(n) => format!("{}\t(x{n})", cells.join("\t")),
        None => cells.join("\t"),
    };
    if let Some(p) = r["position"].as_u64() {
        text = format!("@{p}\t{text}");
    }
    text
}

/// Legacy JSON keeps the server fields at the top level. Versioned lines
/// keep the event data separate from CLI metadata.
#[cfg(feature = "auth")]
fn print_event(out: &mut impl std::io::Write, event: &str, data: &J, fmt: &str) -> Result<()> {
    if fmt == "jsonl" {
        return crate::cli::report::line(
            out,
            &json!({
                "version": crate::cli::report::VERSION, "type":"event", "event":event, "data":data
            }),
        );
    }
    if fmt == "json" {
        let mut d = data.clone();
        d.as_object_mut()
            .context("invalid live event data")?
            .insert("event".into(), event.into());
        return crate::cli::report::line(out, &d);
    }
    match event {
        "snapshot" | "reset" => {
            if let Some(v) = data.get("value") {
                writeln!(out, "# {event} at commit {}: {v}", data["commit"])?;
                return Ok(());
            }
            if data["more"] != true || !data["rows"].as_array().is_some_and(|r| r.is_empty()) {
                writeln!(
                    out,
                    "# {event} at commit {}: {}",
                    data["commit"],
                    data["vars"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|v| format!("?{}", v.as_str().unwrap_or("")))
                        .collect::<Vec<_>>()
                        .join("\t")
                )?;
            }
            for r in data["rows"].as_array().into_iter().flatten() {
                writeln!(out, "{}", row_text(r))?;
            }
        }
        "diff" => {
            writeln!(out, "# commit {} (from {})", data["commit"], data["from"])?;
            if let Some(v) = data.get("value") {
                writeln!(out, "{v}")?;
                return Ok(());
            }
            for r in data["removed"].as_array().into_iter().flatten() {
                writeln!(out, "- {}", row_text(r))?;
            }
            for r in data["added"].as_array().into_iter().flatten() {
                writeln!(out, "+ {}", row_text(r))?;
            }
        }
        _ => writeln!(out, "# {event}: {data}")?,
    }
    Ok(())
}

/// Follow a live query on a server until the stream ends or the process is stopped.
#[cfg(feature = "auth")]
pub fn live(target: crate::cli::target::RemoteTarget, query: &str, fmt: &str) -> Result<()> {
    use crate::remote::Remote;
    use std::io::BufRead;
    let crate::cli::target::RemoteTarget { base, dataset } = target;
    let r = Remote::open_base(base)?;
    let enc = |s: &str| -> String { form_urlencoded::byte_serialize(s.as_bytes()).collect() };
    let path = format!(
        "/api/v1/datasets/{}/live?query={}",
        enc(&dataset),
        enc(query)
    );
    let resp = r.check(
        r.req(reqwest::Method::GET, &path)
            .header("accept", "text/event-stream")
            .send(),
        Some(&dataset),
    )?;
    crate::cli::report::read_stdout(|out| {
        let mut emitted = false;
        let read = (|| -> Result<()> {
            let reader = std::io::BufReader::new(resp);
            let (mut event, mut data) = (String::new(), String::new());
            let mut more_pages = false;
            for line in reader.lines() {
                let line = line.context("the live query's stream")?;
                if line.is_empty() {
                    if !event.is_empty() {
                        let d: J =
                            serde_json::from_str(&data).context("invalid live event JSON")?;
                        if event == "error" && fmt == "jsonl" {
                            bail!("{}", d["error"].as_str().unwrap_or("the live query ended"));
                        }
                        print_event(out, &event, &d, fmt)?;
                        emitted = true;
                        if matches!(event.as_str(), "snapshot" | "reset") {
                            more_pages = d["more"] == true;
                        }
                        if event == "error" {
                            bail!("{}", d["error"].as_str().unwrap_or("the live query ended"));
                        }
                    }
                    event.clear();
                    data.clear();
                    continue;
                }
                if let Some(v) = line.strip_prefix("event:") {
                    event = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(v.strip_prefix(' ').unwrap_or(v));
                }
            }
            if fmt == "jsonl" && (!event.is_empty() || !data.is_empty()) {
                bail!("incomplete live event");
            }
            if fmt == "jsonl" && more_pages {
                bail!("incomplete live snapshot");
            }
            Ok(())
        })();
        if emitted && fmt == "jsonl" {
            return read.context(crate::cli::report::Partial("partial live query".into()));
        }
        read
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The listing says when a view evaluates its query again, and why.
    #[test]
    fn the_listing_shows_the_mode() {
        let v =
            serde_json::json!({ "evaluation": "recompute", "evaluationReason": "RDFS on read" });
        assert_eq!(evaluation_text(&v), "recompute (RDFS on read)");
        assert_eq!(evaluation_text(&serde_json::json!({})), "-");
    }

    #[test]
    fn local_views_are_managed() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        {
            let ds = sparkles::Dataset::open(&db).unwrap();
            ds.update("INSERT DATA { <urn:a> <urn:in> <urn:t> . <urn:b> <urn:in> <urn:t> }")
                .unwrap();
        }
        let args = |cmd: ViewsCmd| ViewsArgs {
            cmd,
            loc: Some(db.clone()),
            format: "json".into(),
            server: None,
            dataset: None,
            insecure_http: false,
        };
        let q = "SELECT ?t (COUNT(?p) AS ?n) WHERE { ?p <urn:in> ?t } GROUP BY ?t";
        let j = local(
            &db,
            &args(ViewsCmd::Put {
                name: "sizes".into(),
                query: Some(q.into()),
                query_file: None,
                def: None,
                principal: None,
                as_graph: false,
                graph: None,
                declassify: false,
                wait: 30.0,
                quiet: QuietArg::default(),
            }),
            StoreOptions::default(),
        )
        .unwrap();
        assert_eq!(j["state"], "current", "{j}");
        assert_eq!(j["rows"], 1);
        print(&j, "text").unwrap();
        let j = local(&db, &args(ViewsCmd::List), StoreOptions::default()).unwrap();
        assert_eq!(j["views"][0]["name"], "sizes");
        assert_eq!(evaluation_text(&j["views"][0]), "incremental");
        print(&j, "text").unwrap();
        let j = local(
            &db,
            &args(ViewsCmd::Explain {
                query: Some("SELECT * WHERE { ?s <urn:p>+ ?o }".into()),
                query_file: None,
            }),
            StoreOptions::default(),
        )
        .unwrap();
        assert!(j["plan"].to_string().contains("FixedPoint"), "{j}");
        let j = local(
            &db,
            &args(ViewsCmd::Explain {
                query: Some("SELECT * WHERE { ?s !<urn:p> ?o }".into()),
                query_file: None,
            }),
            StoreOptions::default(),
        )
        .unwrap();
        assert!(j["plan"].to_string().contains("recompute"), "{j}");
        let j = local(
            &db,
            &args(ViewsCmd::Delete {
                name: "sizes".into(),
                drop_graph: false,
            }),
            StoreOptions::default(),
        )
        .unwrap();
        assert_eq!(j["deleted"], "sizes");
        assert!(!db.join("views/sizes").exists());
    }

    #[cfg(feature = "auth")]
    #[test]
    fn live_events_print() {
        // every kind of term, as the server serializes it
        let terms = [
            r#"<<( <urn:s> <urn:p> <<( _:b <urn:p> "o" )>> )>>"#,
            r#""a\"\\\t\n\u0001\u0000\u007F é""#,
            r#""x"@en"#,
            r#""x"@ar--rtl"#,
            r#""1"^^<http://www.w3.org/2001/XMLSchema#integer>"#,
            "_:b0",
        ];
        let mut values: Vec<J> = [
            oxrdf::Triple::new(
                oxrdf::NamedNode::new_unchecked("urn:s"),
                oxrdf::NamedNode::new_unchecked("urn:p"),
                oxrdf::Triple::new(
                    oxrdf::BlankNode::new_unchecked("b"),
                    oxrdf::NamedNode::new_unchecked("urn:p"),
                    oxrdf::Literal::from("o"),
                ),
            )
            .into(),
            oxrdf::Literal::from("a\"\\\t\n\u{1}\0\u{7f} é").into(),
            oxrdf::Literal::new_language_tagged_literal_unchecked("x", "en").into(),
            oxrdf::Literal::new_directional_language_tagged_literal_unchecked(
                "x",
                "ar",
                oxrdf::BaseDirection::Rtl,
            )
            .into(),
            oxrdf::Literal::from(1).into(),
            oxrdf::BlankNode::new_unchecked("b0").into(),
        ]
        .iter()
        .map(sparkles::sparql::results::term_json)
        .collect();
        values.push(J::Null);
        let snap = json!({ "commit": 3, "vars": ["p"], "rows": [{ "values": [{ "type": "uri", "value": "urn:a" }] }], "more": false });
        let mut out = Vec::new();
        print_event(&mut out, "snapshot", &snap, "text").unwrap();
        let diff = json!({
            "commit": 4,
            "from": 3,
            "removed": [{ "values": [{ "type": "uri", "value": "urn:a" }] }],
            "added": [
                { "values": [{ "type": "literal", "value": "x", "xml:lang": "en" }], "count": 2 },
                { "values": values, "position": 1 },
            ],
        });
        print_event(&mut out, "diff", &diff, "text").unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!(
                "# snapshot at commit 3: ?p\n<urn:a>\n# commit 4 (from 3)\n- <urn:a>\n\
                 + \"x\"@en\t(x2)\n+ @1\t{}\tUNDEF\n",
                terms.join("\t")
            )
        );
        let mut out = Vec::new();
        print_event(&mut out, "diff", &diff, "json").unwrap();
        let mut expected = diff;
        expected["event"] = "diff".into();
        assert_eq!(serde_json::from_slice::<J>(&out).unwrap(), expected);
    }
}
