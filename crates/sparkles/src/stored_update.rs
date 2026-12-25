//! The governance of a stored update's run: its preconditions, its review policy and the
//! record of the definition in the commit.
//!
//! The preconditions run as part of the write's own
//! [`Precondition`](crate::guard::Precondition), so the store checks them with the writer
//! lock held, on the head the update would change. No other commit can come between a
//! check and the write. A dry run checks them as a write does and reports a refusal in its
//! preview.
//!
//! A condition judges the whole dataset, as a write guard does. A caller that is limited to
//! some graphs is therefore refused, because its view could hide what the condition looks
//! for, and an answer about graphs outside the view would disclose them.

use crate::error::{Error, Result};
use crate::gate::{Check, CheckKind, DataGraph, GateControls, Inputs, Severity, Shapes, Status};
use crate::guard::{Precondition, WriteOptions};
use crate::sparql::QueryOptions;
use crate::store::Snapshot;
use crate::stored::{Bindings, Stored, UpdateCondition};
use crate::task::Cancellation;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// The start of the [`Error::Conflict`] message of a run that must be staged for review.
pub const REVIEW_REQUIRED: &str = "review-required: ";

/// The commit message of a governed run that names none.
pub fn commit_message(name: &str, stored: &Stored) -> String {
    format!("stored update {name} (version {})", stored.version.version)
}

/// Apply the policy of the stored update `stored`, resolved as `name`, to the options
/// `opts` of a run with the parameter values `bindings`. Call it last, after every other
/// write option is set, since the preconditions run under these options. A precondition
/// that `opts` already has is checked first.
///
/// The preconditions and the update are one run with one allowance. The timeout becomes a
/// deadline that starts here, and the rows that every condition and the update produce
/// count together against `max_rows_produced`. A condition that is still running stops at
/// the earlier of the run's deadline and the write's, and when a cancellation source of
/// either is set, since it holds the writer lock meanwhile.
///
/// `on_main` says whether the run writes `main`. A definition with `review` is refused
/// there with [`Error::Conflict`] unless the run is a preview.
pub fn govern(
    name: &str,
    stored: &Stored,
    bindings: &Bindings,
    on_main: bool,
    opts: &mut QueryOptions,
) -> Result<()> {
    let def = &stored.definition;
    if !def.is_governed() {
        return Ok(());
    }
    if def.review && on_main && opts.write.dry_run.is_none() {
        return Err(Error::Conflict(format!(
            "{REVIEW_REQUIRED}the stored update '{name}' is staged for review: run it on a branch and merge that branch, or preview it with a dry run"
        )));
    }
    if opts.write.message.is_none() {
        opts.write.message = Some(commit_message(name, stored).into());
    }
    if def.preconditions.is_empty() {
        return Ok(());
    }
    if opts.graphs.is_some() || opts.write.graphs.is_some() {
        return Err(Error::NotPermitted(format!(
            "the stored update '{name}' has preconditions on the whole dataset, and this caller is limited to some graphs"
        )));
    }
    let conditions: Vec<(UpdateCondition, Bindings)> = def
        .preconditions
        .iter()
        .map(|c| {
            let bound = c
                .ask
                .as_deref()
                .map(|ask| bindings.mentioned_in(ask))
                .unwrap_or_default();
            (c.clone(), bound)
        })
        .collect();
    if let Some(t) = opts.timeout {
        let end = Instant::now()
            .checked_add(t)
            .ok_or_else(|| Error::invalid("query timeout is too large"))?;
        opts.deadline = Some(opts.deadline.map_or(end, |d| d.min(end)));
    }
    if opts.max_rows_produced.is_some() {
        opts.work.get_or_insert_with(Default::default);
    }
    let deadline = opts.write.deadline.into_iter().chain(opts.deadline).min();
    let cancellation = [
        opts.cancellation.clone(),
        opts.write
            .cancel
            .clone()
            .map(|flag| Cancellation::from_flags([flag])),
        opts.write.cancellation.clone(),
    ]
    .into_iter()
    .flatten()
    .reduce(|a, b| a.combine(&b));
    let earlier = opts.write.precondition.take();
    // The caller's budgets, deadline and cancellation hold, while its choice of USING
    // graphs and of the aggregates' reading must not decide a condition. Inferences on
    // read are left out too, so that a condition judges the stored facts of the state
    // that it is given, whichever surface runs the update.
    let base = QueryOptions {
        write: WriteOptions::default(),
        default_graph_uris: Vec::new(),
        named_graph_uris: Vec::new(),
        default_graph_extra: Vec::new(),
        rdfs: None,
        reasoning: None,
        timeout: None,
        deadline,
        cancellation: cancellation.clone(),
        aggregate_errors: None,
        initial_bindings: Vec::new(),
        list_bindings: Vec::new(),
        forbid_service: true,
        no_cache: true,
        ..opts.clone()
    };
    let write = WriteOptions {
        deadline,
        cancel: opts.cancel.clone(),
        cancellation,
        ..Default::default()
    };
    opts.write.precondition = Some(Precondition::new(move |head: &Snapshot| {
        if let Some(p) = &earlier {
            p.check(head)?;
        }
        let head = Arc::new(head.clone());
        for (c, bound) in &conditions {
            write.check()?;
            check(c, bound, &head, &base)?;
        }
        write.check()
    }));
    Ok(())
}

/// Check one condition on `head`.
fn check(
    c: &UpdateCondition,
    bound: &Bindings,
    head: &Arc<Snapshot>,
    base: &QueryOptions,
) -> Result<()> {
    if let Some(ask) = &c.ask {
        let opts = QueryOptions {
            initial_bindings: bound.initial.clone(),
            list_bindings: bound.lists.clone(),
            ..base.clone()
        };
        return if crate::sparql::query(head.clone(), ask, &opts)?.boolean {
            Ok(())
        } else {
            Err(Error::PreconditionFailed(c.message.clone()))
        };
    }
    let check = Check {
        iri: oxrdf::NamedNode::new_unchecked("urn:x-sparkles:stored-update:precondition"),
        severity: Severity::Violation,
        label: None,
        kind: CheckKind::Shacl {
            shapes: Shapes::Inline(c.shapes.clone().unwrap_or_default()),
            data_graph: DataGraph::Default,
            inferences: false,
        },
    };
    let inputs = Inputs {
        before: head,
        after: head,
        stored: None,
        timeout: None,
    };
    let controls = GateControls {
        budgets: crate::Budgets {
            timeout: None,
            max_rows: base.max_rows,
            max_memory_bytes: base.max_memory_bytes,
            max_rows_produced: base.max_rows_produced,
            max_spill_bytes: base.max_spill_bytes,
        },
        deadline: base.deadline,
        cancel: base.cancel.clone(),
        cancellation: base.cancellation.clone(),
        pool: base.pool.clone(),
        work: base.work.clone(),
        ..Default::default()
    };
    let r = crate::gate::run_check(&check, &inputs, &controls);
    if r.code == Some("budget-exceeded")
        && let Some(b) = spent(base)
    {
        return Err(Error::BudgetExceeded(b));
    }
    let first = r.messages.first().map(String::as_str).unwrap_or_default();
    match (r.status, r.code) {
        (Status::Passed, _) => Ok(()),
        (Status::Failed, _) => Err(Error::PreconditionFailed(format!("{}: {first}", c.message))),
        (Status::Error, Some("check-timeout")) => Err(Error::Timeout),
        (Status::Error, Some("check-cancelled")) => Err(Error::Cancelled),
        // a condition that cannot be checked never passes
        (Status::Error, _) => Err(Error::Invalid(format!(
            "the update's SHACL precondition could not be checked: {first}"
        ))),
    }
}

/// The budget of produced rows of the run, once its conditions have passed it.
fn spent(base: &QueryOptions) -> Option<crate::Budget> {
    let limit = base.max_rows_produced?;
    let requested = base.work.as_ref()?.load(Ordering::Relaxed);
    (requested > limit).then_some(crate::Budget {
        kind: crate::BudgetKind::RowsProduced,
        limit,
        requested,
    })
}

#[cfg(test)]
mod tests;
