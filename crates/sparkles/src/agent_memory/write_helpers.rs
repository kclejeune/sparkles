//! Dry-run preview, precondition, and write-outcome formatting helpers shared by
//! `assert_facts` and MCP write tools.

use super::error::ToolError;
use super::render::{Prefixes, Terms};
use crate::guard::Precondition;
use crate::store::Snapshot;
use serde_json::{Value, json};
use std::time::Instant;

/// The most changed quads a dry run lists.
pub const MAX_CHANGES: usize = 100;

/// Format a non-negative finite number as an integer JSON value when exact.
pub fn number(x: f64) -> Value {
    if x.fract() == 0.0 && (0.0..9e15).contains(&x) {
        Value::from(x as u64)
    } else {
        Value::from(x)
    }
}

/// Validate `dryRun` and `changes` preview arguments against [`MAX_CHANGES`].
pub fn validate_dry_run_changes(
    dry_run: Option<bool>,
    default_dry_run: bool,
    changes: Option<usize>,
) -> Result<(bool, usize), ToolError> {
    let dry_run = dry_run.unwrap_or(default_dry_run);
    let changes = changes.unwrap_or(0);
    if changes > MAX_CHANGES {
        return Err(ToolError::bad_argument(format!(
            "changes must be at most {MAX_CHANGES}"
        )));
    }
    if changes > 0 && !dry_run {
        return Err(ToolError::bad_argument("changes needs dryRun"));
    }
    Ok((dry_run, changes))
}

/// Build dry-run preview options when `dry_run` is enabled.
pub fn dry_run_options(dry_run: bool, changes: usize) -> Option<crate::preview::DryRun> {
    dry_run.then_some(crate::preview::DryRun {
        changes,
        ..Default::default()
    })
}

/// Error returned when a write guard rejects a write for a caller with a restricted
/// graph view (which must not learn the guard's full-dataset findings).
pub fn restricted_validation_failed(subject: &str) -> ToolError {
    ToolError::new(
        "validation-failed",
        422,
        format!("{subject} not conform to the dataset's validation guard; nothing was written"),
    )
}

/// Serialize the write guard's validation summary unless the caller is restricted to a
/// subset of graphs (the summary covers the whole dataset).
pub fn validation_json(
    validation: Option<&crate::guard::ValidationSummary>,
    restricted: bool,
) -> Option<Value> {
    validation
        .filter(|_| !restricted)
        .and_then(|v| serde_json::to_value(v).ok())
}

/// Elapsed wall time since `t0` in milliseconds, rounded to microseconds.
pub fn elapsed_ms(t0: Instant) -> f64 {
    (t0.elapsed().as_secs_f64() * 1e6).round() / 1000.0
}

/// Check that `head` is still commit `expected`, returning `PreconditionFailed` otherwise.
pub fn check_if_head(head: &Snapshot, expected: u64) -> crate::Result<()> {
    if head.commit == expected {
        Ok(())
    } else {
        Err(crate::Error::PreconditionFailed(format!(
            "ifHead: the head of the dataset is commit {}, not {expected}",
            head.commit
        )))
    }
}

/// `ifHead`: the write goes ahead only while commit `expected` is the dataset's head.
pub fn if_head(expected: u64) -> Precondition {
    Precondition::new(move |head: &Snapshot| check_if_head(head, expected))
}

/// The result of a dry run: what the commit would be, its counts by graph, the first
/// `changes` changed quads as rendered terms, and the checks the write would meet.
pub fn preview_json(
    dataset: &str,
    p: &crate::preview::Preview,
    prefixes: &Prefixes,
    restricted: bool,
    changes: usize,
    elapsed_ms: f64,
) -> Value {
    let c = p.receipt_commit();
    let mut terms = Terms::new(prefixes, 500);
    let mut out = json!({
        "dataset": dataset,
        "dryRun": true,
        "committed": false,
        "wouldCommit": p.commit.is_some(),
        "outcome": p.outcome().name(),
        "head": p.head.seq,
        "commit": c.seq,
        "inserted": if p.commit.is_some() { c.inserted } else { 0 },
        "deleted": if p.commit.is_some() { c.deleted } else { 0 },
        "graphs": p.graphs.iter().map(|g| {
            let name = match &g.graph {
                oxrdf::GraphName::DefaultGraph => Value::Null,
                oxrdf::GraphName::NamedNode(n) => json!(terms.term(&oxrdf::Term::NamedNode(n.clone()))),
                oxrdf::GraphName::BlankNode(b) => json!(b.to_string()),
            };
            json!({ "graph": name, "inserted": g.inserted, "deleted": g.deleted })
        }).collect::<Vec<_>>(),
        "storage": if p.storage.refused.is_some() { "refused" } else { "fits" },
        "elapsedMs": elapsed_ms,
    });
    if let Some(m) = &p.message {
        out["message"] = json!(m.as_ref());
    }
    if let Some(total) = p.changes_total.filter(|_| changes > 0) {
        let rows: Vec<Value> = p
            .changes
            .iter()
            .take(changes)
            .map(|(op, q)| {
                let mut line = format!(
                    "{} {} {} {}",
                    op.sign(),
                    terms.term(&q.subject.clone().into()),
                    terms.term(&oxrdf::Term::NamedNode(q.predicate.clone())),
                    terms.term(&q.object),
                );
                match &q.graph_name {
                    oxrdf::GraphName::DefaultGraph => {}
                    oxrdf::GraphName::NamedNode(n) => {
                        line.push(' ');
                        line.push_str(&terms.term(&oxrdf::Term::NamedNode(n.clone())));
                    }
                    oxrdf::GraphName::BlankNode(b) => {
                        line.push(' ');
                        line.push_str(&b.to_string());
                    }
                }
                json!(line)
            })
            .collect();
        out["changes"] = json!({
            "total": total,
            "truncated": (rows.len() as u64) < total,
            "quads": rows,
        });
    }
    if let Some(v) = validation_json(p.validation.as_deref(), restricted) {
        out["validation"] = v;
    }
    match p.outcome() {
        crate::preview::Outcome::Rejected if restricted => {
            out["error"] = json!(
                "the update does not conform to the dataset's validation guard; it would not be committed"
            );
        }
        _ => {
            if let Some(e) = p.error() {
                out["error"] = json!(e);
            }
        }
    }
    out["prefixes"] = json!(terms.used());
    out
}
