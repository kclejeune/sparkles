//! `sparkles diff`: quads added and removed between two commits.

use super::branch;
use crate::cli::report;
use anyhow::{Context, Result, bail};
use sparkles::store::{DiffOp, DiffOptions, StoreOptions};
use std::io::Write;

use std::time::Instant;

#[derive(clap::Args)]
pub struct DiffArgs {
    #[command(flatten)]
    target: crate::cli::target::ReadTarget,
    pub from: String,
    #[arg(default_value = "head")]
    pub to: String,
    /// only this graph (an IRI, or `default`)
    #[arg(long)]
    pub graph: Option<String>,
    /// diff (lines marked + and -), json, jsonl, count, patch (RDF Patch) or
    /// patch-binary (RDF Patch in RDF Thrift)
    #[arg(long, default_value = "diff")]
    pub format: String,
}

pub fn run(args: DiffArgs, opts: StoreOptions) -> Result<()> {
    let DiffArgs {
        target,
        from,
        to,
        graph,
        format,
    } = args;
    let format = format.as_str();
    if !matches!(
        format,
        "diff" | "json" | "jsonl" | "count" | "patch" | "patch-binary"
    ) {
        bail!("unknown format {format:?}: use diff, json, jsonl, count, patch or patch-binary");
    }
    let loc = match target.resolve("diff")? {
        crate::cli::target::Target::Local(loc) => loc,
        #[cfg(feature = "auth")]
        crate::cli::target::Target::Remote(target) => {
            let mut params = vec![("from", from), ("to", to)];
            if let Some(graph) = graph {
                params.push(("graph", graph));
            }
            let media = match format {
                "json" => "application/json",
                "patch" => "application/rdf-patch",
                "patch-binary" => "application/rdf-patch+thrift",
                "diff" => "text/x-sparkles-diff",
                _ => bail!("unsupported remote diff format {format}"),
            };
            return crate::cli::target::read_remote(target, "diff", &params, media);
        }
    };
    let store = branch::open_db(&loc, opts)?;
    let graph = match graph.as_deref() {
        None => None,
        Some("default") => Some(oxrdf::GraphName::DefaultGraph),
        Some(g) => Some(oxrdf::GraphName::NamedNode(
            oxrdf::NamedNode::new(g).with_context(|| format!("invalid graph IRI {g:?}"))?,
        )),
    };
    let t = Instant::now();
    let d = store.diff(
        &from.parse()?,
        &to.parse()?,
        &DiffOptions {
            graph,
            ..Default::default()
        },
    )?;
    eprintln!(
        "commit {} → commit {}: +{} −{} ({}, {:.1} ms)",
        d.from.commit.seq,
        d.to.commit.seq,
        d.added,
        d.removed,
        d.method.as_str(),
        t.elapsed().as_secs_f64() * 1000.0
    );
    report::read_stdout(|out| {
        let mut out = std::io::BufWriter::new(out);
        match format {
            "count" => writeln!(out, "+{} -{}", d.added, d.removed)?,
            "json" | "jsonl" => {
                let lines = format == "jsonl";
                if !lines {
                    write!(out, "{{\"quads\":[")?;
                }
                for (index, (op, q)) in d.iter().enumerate() {
                    let mut quad = serde_json::json!({
                        "op": op.sign().to_string(),
                        "subject": q.subject.to_string(),
                        "predicate": q.predicate.to_string(),
                        "object": q.object.to_string(),
                        "graph": match &q.graph_name {
                            oxrdf::GraphName::DefaultGraph => serde_json::Value::Null,
                            g => g.to_string().into(),
                        },
                    });
                    if lines {
                        quad["type"] = "change".into();
                        quad["version"] = report::VERSION.into();
                        report::line(&mut out, &quad)?;
                    } else {
                        if index != 0 {
                            write!(out, ",")?;
                        }
                        serde_json::to_writer(&mut out, &quad)?;
                    }
                }
                let summary = serde_json::json!({
                    "type": "summary", "version": report::VERSION,
                    "from": { "selector": d.from.at.to_string(), "commit": d.from.commit },
                    "to": { "selector": d.to.at.to_string(), "commit": d.to.commit },
                    "added": d.added,
                    "removed": d.removed,
                    "method": d.method.as_str(),
                });
                if lines {
                    report::line(&mut out, &summary)?;
                } else {
                    write!(out, "]")?;
                    for (key, value) in summary.as_object().unwrap() {
                        write!(out, ",\"{key}\":{value}")?;
                    }
                    writeln!(out, "}}")?;
                }
            }
            "patch" | "patch-binary" => {
                use sparkles::patch::{PatchWriter, commit_iri, write_patch};
                let id = store.dataset_id();
                let quads: Vec<(DiffOp, oxrdf::Quad)> = d.iter().collect();
                let mut w = PatchWriter::new(&mut out, format == "patch-binary");
                write_patch(
                    &mut w,
                    &commit_iri(id, d.to.commit.seq),
                    Some(&commit_iri(id, d.from.commit.seq)),
                    quads.iter().map(|(op, q)| (*op, q)),
                )?;
            }
            _ => {
                for (op, q) in d.iter() {
                    let sign = if op == DiffOp::Add { '+' } else { '-' };
                    writeln!(out, "{sign} {}", sparkles::annotations::nquads_line(&q))?;
                }
            }
        }
        out.flush()?;
        Ok(())
    })
}
