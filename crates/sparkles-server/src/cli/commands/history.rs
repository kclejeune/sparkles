//! `sparkles history`: recorded changes of a range of commits from the change log.

use anyhow::{Context, Result, bail};
use sparkles::store::{DiffOp, HistoryBound, HistoryQuery, Store, StoreOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

/// The arguments of `sparkles history`.
#[derive(clap::Args)]
pub struct HistoryArgs {
    #[arg(long)]
    pub loc: PathBuf,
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
    /// text or json
    #[arg(long, default_value = "text")]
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
    if !matches!(a.format.as_str(), "text" | "json") {
        bail!("unknown format {:?}: use text or json", a.format);
    }
    let store = Store::open_existing(&a.loc, opts, None)?;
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
    for u in &r.unrecorded {
        eprintln!(
            "commits {}..{} are not recorded ({})",
            u.from,
            u.to,
            serde_json::to_value(u.reason)?.as_str().unwrap_or("")
        );
    }
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for c in &r.changes {
        if a.format == "json" {
            let j = serde_json::json!({
                "commit": c.commit.seq,
                "timestamp": c.commit.timestamp(),
                "kind": c.commit.kind.name(),
                "author": c.commit.author.as_deref(),
                "message": c.commit.message.as_deref(),
                "op": match c.op { DiffOp::Add => "add", DiffOp::Remove => "remove" },
                "quad": sparkles::annotations::nquads_line(&c.quad),
            });
            writeln!(out, "{j}")?;
        } else {
            let who = match (&c.commit.author, &c.commit.message) {
                (Some(a), Some(m)) => format!("  # {a}: {m}"),
                (Some(a), None) => format!("  # {a}"),
                (None, Some(m)) => format!("  # {m}"),
                (None, None) => String::new(),
            };
            writeln!(
                out,
                "{:>8}  {}  {} {}{who}",
                c.commit.seq,
                c.commit.timestamp(),
                c.op.sign(),
                sparkles::annotations::nquads_line(&c.quad)
            )?;
        }
    }
    Ok(())
}
