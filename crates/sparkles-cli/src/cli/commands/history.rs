//! `sparkles history`: recorded changes of a range of commits from the change log.

use crate::cli::report;
use crate::cli::style::{Style, sanitize_inline};
use anyhow::{Context, Result, bail};
use sparkles::store::{
    DiffOp, HistoryBound, HistoryChange, HistoryPeriod, HistoryQuery, Store, StoreOptions,
};
use std::io::{self, Write};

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
        } else {
            write_changes_text(&mut out, &r.changes, Style::stdout())?;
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
        } else {
            write_periods_text(&mut out, &r.periods, Style::stdout())?;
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

/// Stream history changes incrementally without buffering formatted quads or
/// padding lines by arbitrary-length literals.
fn write_changes_text(
    out: &mut impl Write,
    changes: &[HistoryChange],
    style: Style,
) -> io::Result<()> {
    for c in changes {
        let seq = format!("{:>8}", c.commit.seq);
        let ts = sanitize_inline(&c.commit.timestamp());
        let op = match c.op {
            DiffOp::Add => style.bold_ok("+"),
            DiffOp::Remove => style.bold_err("-"),
        };
        let quad = sanitize_inline(&sparkles::annotations::nquads_line(&c.quad));
        let who = match (&c.commit.author, &c.commit.message) {
            (Some(a), Some(m)) => {
                let note = format!("# {}: {}", sanitize_inline(a), sanitize_inline(m));
                format!("  {}", style.dim(&note))
            }
            (Some(a), None) => {
                let note = format!("# {}", sanitize_inline(a));
                format!("  {}", style.dim(&note))
            }
            (None, Some(m)) => {
                let note = format!("# {}", sanitize_inline(m));
                format!("  {}", style.dim(&note))
            }
            (None, None) => String::new(),
        };
        writeln!(
            out,
            "{}  {}  {} {quad}{who}",
            style.code(&seq),
            style.dim(&ts),
            op,
        )?;
    }
    Ok(())
}

/// Stream history validity periods incrementally without buffering formatted quads.
fn write_periods_text(
    out: &mut impl Write,
    periods: &[HistoryPeriod],
    style: Style,
) -> io::Result<()> {
    for p in periods {
        let from_raw = p.from.map_or_else(|| "?".to_string(), |n| n.to_string());
        let to_raw = match p.to {
            Some(n) => n.to_string(),
            None if p.to_unknown => "?".to_string(),
            None => "now".to_string(),
        };
        let from_padded = format!("{from_raw:>8}");
        let to_padded = format!("{to_raw:<8}");
        let from_styled = if from_raw == "?" {
            style.dim(&from_padded)
        } else {
            style.code(&from_padded)
        };
        let to_styled = if to_raw == "now" {
            style.ok(&to_padded)
        } else if to_raw == "?" {
            style.dim(&to_padded)
        } else {
            style.code(&to_padded)
        };
        let quad = sanitize_inline(&sparkles::annotations::nquads_line(&p.quad));
        writeln!(out, "{from_styled}{}{to_styled}  {quad}", style.dim(".."))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::style::strip_ansi;
    use oxrdf::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
    use sparkles::commit::CommitKind;
    use sparkles::store::ChangeCommit;
    use std::sync::Arc;

    fn sample_quad(obj: &str) -> Quad {
        Quad::new(
            NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://example.org/s")),
            NamedNode::new_unchecked("http://example.org/p"),
            Term::Literal(Literal::new_simple_literal(obj)),
            GraphName::DefaultGraph,
        )
    }

    #[test]
    fn history_streams_without_huge_quad_padding_and_sanitizes_controls() {
        let huge = "x".repeat(500);
        let commit1 = Arc::new(ChangeCommit {
            seq: 1,
            timestamp_ms: 1_700_000_000_000,
            kind: CommitKind::Update,
            bulk: false,
            inserted: 1,
            deleted: 0,
            author: Some(Arc::from("alice\x1b[31m")),
            message: Some(Arc::from("note\x1b]0;pwn\x07\u{9b}1m\nnext")),
        });
        let commit2 = Arc::new(ChangeCommit {
            seq: 2,
            timestamp_ms: 1_700_000_001_000,
            kind: CommitKind::Update,
            bulk: false,
            inserted: 0,
            deleted: 1,
            author: None,
            message: Some(Arc::from("ok")),
        });
        let changes = vec![
            HistoryChange {
                commit: commit1,
                op: DiffOp::Add,
                quad: sample_quad(&huge),
            },
            HistoryChange {
                commit: commit2,
                op: DiffOp::Remove,
                quad: sample_quad("short\x1b[31m\x07\u{9b}1m"),
            },
        ];

        let mut plain_buf = Vec::new();
        write_changes_text(&mut plain_buf, &changes, Style::plain()).unwrap();
        let plain = String::from_utf8(plain_buf).unwrap();
        assert!(!plain.contains('\x1b'));
        assert!(!plain.contains('\x07'));
        assert!(!plain.contains('\u{9b}'));
        let lines: Vec<&str> = plain.lines().collect();
        assert_eq!(lines.len(), 2);
        // The short second quad must NOT be padded to the 500-char literal on line 1.
        assert!(
            lines[1].len() < 160,
            "short quad line was padded by huge literal: len={}",
            lines[1].len()
        );
        assert!(lines[1].contains("# ok"));

        let mut styled_buf = Vec::new();
        write_changes_text(&mut styled_buf, &changes, Style::styled()).unwrap();
        let styled = String::from_utf8(styled_buf).unwrap();
        assert!(styled.contains("\x1b[1;32m+\x1b[0m"));
        assert!(styled.contains("\x1b[1;31m-\x1b[0m"));
        assert!(!styled.contains('\x07'));
        assert!(!styled.contains('\u{9b}'));
        assert_eq!(strip_ansi(&styled), plain);

        let periods = vec![
            HistoryPeriod {
                quad: sample_quad(&huge),
                from: Some(1),
                from_unknown: false,
                to: None,
                to_unknown: false,
            },
            HistoryPeriod {
                quad: sample_quad("tiny\x1b[31m\u{9b}1m"),
                from: None,
                from_unknown: true,
                to: Some(2),
                to_unknown: false,
            },
        ];
        let mut p_plain = Vec::new();
        write_periods_text(&mut p_plain, &periods, Style::plain()).unwrap();
        let p_plain = String::from_utf8(p_plain).unwrap();
        assert!(!p_plain.contains('\x1b'));
        assert!(!p_plain.contains('\u{9b}'));
        assert_eq!(p_plain.lines().count(), 2);

        let mut p_styled = Vec::new();
        write_periods_text(&mut p_styled, &periods, Style::styled()).unwrap();
        let p_styled = String::from_utf8(p_styled).unwrap();
        assert!(p_styled.contains("\x1b[32mnow     \x1b[0m"));
        assert!(!p_styled.contains('\u{9b}'));
        assert_eq!(strip_ansi(&p_styled), p_plain);
    }
}
