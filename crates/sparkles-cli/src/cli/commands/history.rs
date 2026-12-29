//! `sparkles history`: recorded changes of a range of commits from the change log.

use crate::cli::report;
use crate::cli::style::{Column, Style, Table};
use anyhow::{Context, Result, bail};
use sparkles::store::{DiffOp, HistoryBound, HistoryQuery, Store, StoreOptions};
use std::io::Write;

use std::time::Instant;

/// The arguments of `sparkles history`.
#[derive(clap::Args)]
pub struct HistoryArgs {
    #[command(flatten)]
    target: crate::cli::target::ReadTarget,
    /// a subject (an IRI, or an N-Triples term); repeat for several
    #[arg(long)]
    pub subject: Vec<String>,
    /// a predicate IRI; repeat for several
    #[arg(long)]
    pub predicate: Vec<String>,
    /// an object (an IRI, or an N-Triples term such as '"Ann"@en'); repeat for several
    #[arg(long)]
    pub object: Vec<String>,
    /// a graph IRI, or `default`; repeat for several
    #[arg(long)]
    pub graph: Vec<String>,
    /// the first commit read (N, commit:N, time:<RFC 3339>, snapshot:NAME, head)
    #[arg(long)]
    pub from: Option<String>,
    /// the last commit read (by default the head)
    #[arg(long)]
    pub to: Option<String>,
    /// only additions (add) or only removals (remove)
    #[arg(long)]
    pub op: Option<String>,
    /// the most changes listed
    #[arg(long, default_value_t = 100)]
    pub limit: usize,
    /// newest commits first
    #[arg(long)]
    pub desc: bool,
    /// list the ranges of commits during which each quad held, and not its changes
    #[arg(long, conflicts_with_all = ["op", "desc"])]
    pub periods: bool,
    /// Output format: `text`, or `jsonl` (one JSON record per line ending with a
    /// coverage summary; exits 4 when the limit or missing records leave the answer partial).
    #[arg(long, default_value = "text", value_parser = ["text", "json", "jsonl"])]
    pub format: String,
}

/// A term argument: N-Triples syntax, or a bare IRI.
fn term_arg(v: &str) -> Result<oxrdf::Term> {
    let v = v.trim();
    if v.starts_with('<') || v.starts_with('"') || v.starts_with("_:") {
        v.parse::<oxrdf::Term>()
            .map_err(|e| anyhow::anyhow!("invalid term {v:?}: {e}"))
    } else {
        Ok(oxrdf::Term::NamedNode(
            oxrdf::NamedNode::new(v).with_context(|| format!("invalid IRI {v:?}"))?,
        ))
    }
}

pub fn run(a: HistoryArgs, opts: StoreOptions) -> Result<()> {
    let loc = match a.target.resolve("log")? {
        crate::cli::target::Target::Local(loc) => loc,
        #[cfg(feature = "auth")]
        crate::cli::target::Target::Remote(target) => {
            anyhow::ensure!(a.format != "jsonl", "remote changes use --format json");
            let mut params = vec![("limit", a.limit.to_string())];
            for (key, values) in [
                ("subject", a.subject),
                ("predicate", a.predicate),
                ("object", a.object),
                ("graph", a.graph),
            ] {
                params.extend(values.into_iter().map(|v| (key, v)));
            }
            for (key, value) in [("from", a.from), ("to", a.to), ("op", a.op)] {
                if let Some(v) = value {
                    params.push((key, v));
                }
            }
            if a.periods {
                params.push(("periods", "true".into()));
            }
            if a.desc {
                params.push(("order", "desc".into()));
            }
            return crate::cli::target::read_remote(target, "changes", &params, "application/json");
        }
    };
    anyhow::ensure!(a.format != "json", "offline changes use --format jsonl");
    let store = Store::open_existing(&loc, opts, None)?;
    let terms = |v: &[String]| v.iter().map(|t| term_arg(t)).collect::<Result<Vec<_>>>();
    let predicates = terms(&a.predicate)?
        .into_iter()
        .map(|t| match t {
            oxrdf::Term::NamedNode(n) => Ok(n),
            t => bail!("--predicate {t} is not an IRI"),
        })
        .collect::<Result<Vec<_>>>()?;
    let graphs = a
        .graph
        .iter()
        .map(|g| match g.as_str() {
            "default" => Ok(oxrdf::GraphName::DefaultGraph),
            g => Ok(oxrdf::GraphName::NamedNode(
                oxrdf::NamedNode::new(g).with_context(|| format!("invalid graph IRI {g:?}"))?,
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    let bound = |s: &Option<String>| -> Result<Option<HistoryBound>> {
        Ok(match s {
            Some(s) => Some(HistoryBound::At(s.parse()?)),
            None => None,
        })
    };
    let q = HistoryQuery {
        subjects: terms(&a.subject)?,
        predicates,
        objects: terms(&a.object)?,
        graphs,
        from: bound(&a.from)?,
        to: bound(&a.to)?,
        op: match a.op.as_deref() {
            None => None,
            Some("add") => Some(DiffOp::Add),
            Some("remove") => Some(DiffOp::Remove),
            Some(o) => bail!("--op must be add or remove, not {o:?}"),
        },
        limit: a.limit,
        descending: a.desc,
        ..Default::default()
    };
    if a.periods {
        return periods(&store, &q, &a.format);
    }
    let t = Instant::now();
    let r = store.history_changes(&q)?;
    eprintln!(
        "commits {}..{}: {} change(s){} ({:.1} ms)",
        r.from,
        r.to,
        r.changes.len(),
        if r.truncated {
            ", more past --limit"
        } else {
            ""
        },
        t.elapsed().as_secs_f64() * 1000.0
    );
    print_unrecorded(&r.unrecorded)?;
    report::read_stdout(|out| {
        let mut out = std::io::BufWriter::new(out);
        if a.format != "text" {
            for c in &r.changes {
                let j = serde_json::json!({
                    "version": report::VERSION, "type": "change",
                    "commit": c.commit.seq,
                    "timestamp": c.commit.timestamp(),
                    "kind": c.commit.kind.name(),
                    "author": c.commit.author.as_deref(),
                    "message": c.commit.message.as_deref(),
                    "op": match c.op { DiffOp::Add => "add", DiffOp::Remove => "remove" },
                    "quad": sparkles::annotations::nquads_line(&c.quad),
                });
                writeln!(out, "{j}")?;
            }
        } else if !r.changes.is_empty() {
            let style = Style::stdout();
            let has_notes = r
                .changes
                .iter()
                .any(|c| c.commit.author.is_some() || c.commit.message.is_some());
            let mut columns = vec![
                Column::right("commit"),
                Column::left("timestamp"),
                Column::left("op"),
                Column::left("quad"),
            ];
            if has_notes {
                columns.push(Column::left("note"));
            }
            let mut table = Table::new(style, columns);
            for c in &r.changes {
                let op = match c.op {
                    DiffOp::Add => style.bold_ok("+"),
                    DiffOp::Remove => style.bold_err("-"),
                };
                let mut row = vec![
                    style.code(c.commit.seq),
                    style.dim(c.commit.timestamp()),
                    op,
                    sparkles::annotations::nquads_line(&c.quad),
                ];
                if has_notes {
                    let who = match (&c.commit.author, &c.commit.message) {
                        (Some(a), Some(m)) => format!("{a}: {m}"),
                        (Some(a), None) => a.to_string(),
                        (None, Some(m)) => m.to_string(),
                        (None, None) => String::new(),
                    };
                    row.push(style.dim(&who));
                }
                table.row(row);
            }
            table.write_to(&mut out)?;
        }
        if a.format == "jsonl" {
            let partial = r.truncated || !r.unrecorded.is_empty();
            summary(
                &mut out,
                serde_json::json!({
                    "version":report::VERSION, "type":"summary", "head":r.head,
                    "from":r.from, "to":r.to, "count":r.changes.len(),
                    "truncated":r.truncated, "unrecorded":r.unrecorded,
                }),
                partial,
            )?;
        }
        out.flush()?;
        Ok(())
    })
}

fn print_unrecorded(unrecorded: &[sparkles::store::Unrecorded]) -> Result<()> {
    for u in unrecorded {
        eprintln!(
            "commits {}..{} are not recorded ({})",
            u.from,
            u.to,
            serde_json::to_value(u.reason)?.as_str().unwrap_or("")
        );
    }
    Ok(())
}

/// Write the coverage summary that ends a `jsonl` report. A partial answer is an error,
/// which exits 4.
fn summary(out: &mut impl Write, mut j: serde_json::Value, partial: bool) -> Result<()> {
    j["outcome"] = if partial { "partial" } else { "complete" }.into();
    report::line(out, &j)?;
    if partial {
        out.flush()?;
        return Err(report::Partial("partial history, see the coverage summary".into()).into());
    }
    Ok(())
}

/// `--periods`: one line per range of commits during which a quad held.
fn periods(store: &Store, q: &HistoryQuery, format: &str) -> Result<()> {
    let t = Instant::now();
    let r = store.history_periods(q)?;
    eprintln!(
        "commits {}..{}: {} period(s){} ({:.1} ms)",
        r.from,
        r.to,
        r.periods.len(),
        if r.truncated {
            ", more past --limit"
        } else {
            ""
        },
        t.elapsed().as_secs_f64() * 1000.0
    );
    print_unrecorded(&r.unrecorded)?;
    report::read_stdout(|out| {
        let mut out = std::io::BufWriter::new(out);
        if format != "text" {
            for p in &r.periods {
                let quad = sparkles::annotations::nquads_line(&p.quad);
                let j = serde_json::json!({
                    "version": report::VERSION, "type": "period",
                    "from": p.from, "fromUnknown": p.from_unknown,
                    "to": p.to, "toUnknown": p.to_unknown,
                    "quad": quad,
                });
                writeln!(out, "{j}")?;
            }
        } else if !r.periods.is_empty() {
            let style = Style::stdout();
            let mut table = Table::new(
                style,
                vec![
                    Column::right("from"),
                    Column::left("to"),
                    Column::left("quad"),
                ],
            );
            for p in &r.periods {
                let from = p.from.map_or("?".to_string(), |n| n.to_string());
                let to = match p.to {
                    Some(n) => n.to_string(),
                    None if p.to_unknown => "?".to_string(),
                    None => "now".to_string(),
                };
                let from_cell = if from == "?" {
                    style.dim("?")
                } else {
                    style.code(&from)
                };
                let to_cell = if to == "now" {
                    style.ok("now")
                } else if to == "?" {
                    style.dim("?")
                } else {
                    style.code(&to)
                };
                table.row([
                    from_cell,
                    to_cell,
                    sparkles::annotations::nquads_line(&p.quad),
                ]);
            }
            table.write_to(&mut out)?;
        }
        if format == "jsonl" {
            summary(
                &mut out,
                serde_json::json!({
                    "version":report::VERSION, "type":"summary", "head":r.head,
                    "from":r.from, "to":r.to, "count":r.periods.len(),
                    "truncated":r.truncated, "unrecorded":r.unrecorded,
                }),
                r.truncated || !r.unrecorded.is_empty(),
            )?;
        }
        out.flush()?;
        Ok(())
    })
}
