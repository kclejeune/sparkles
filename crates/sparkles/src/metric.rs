//! Runs of governed metrics (item 1328): the answer of a stored definition's
//! [`Metric`](crate::stored::metric::Metric) on one snapshot, with the version of the
//! definition and the commit that produced it.
//!
//! A run evaluates two queries on the snapshot. The first looks for a fact that the metric
//! cannot aggregate, and the second computes the values. Both are compiled from the stored
//! text, whose facts are the same on every evaluation of one commit
//! ([`check_stable`]), so the check holds for the values and the same version gives the
//! same answer on the same commit.

use crate::Dataset;
use crate::error::Result;
use crate::incr::ViewState;
use crate::incr::views::ViewMode;
use crate::sparql::{QueryOptions, QueryResult};
use crate::store::Snapshot;
use crate::stored::metric::{Metric, Source, check_stable, error};
use crate::stored::{Bindings, Stored};
use oxrdf::Term;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Instant;

/// The most rows one run returns.
pub const MAX_ROWS: usize = 10_000;

/// One run of a metric.
#[derive(Clone, Copy, Debug)]
pub struct Run<'a> {
    pub name: &'a str,
    /// the version of the definition, which has a metric
    pub stored: &'a Stored,
    /// the dimensions to group by
    pub by: &'a [String],
    pub bindings: &'a Bindings,
    /// the most rows to return, up to [`MAX_ROWS`]
    pub limit: usize,
}

/// The answer of a metric.
#[derive(Clone, Debug)]
pub struct Answer {
    /// The values with their provenance, as the HTTP and MCP surfaces return them.
    pub json: Value,
    /// The compiled query of the values over the facts. It answers the same rows on its
    /// own when the definition has no parameters.
    pub query: String,
}

/// The view that `metric` may read in place of its query, if one is defined and holds the
/// rows that this run would compute. The view must be maintained, hold the same text, and
/// be evaluated without access restrictions, and the run must read the head with the
/// dataset's own settings.
fn usable_view<'m>(
    ds: &Dataset,
    snap: &Snapshot,
    metric: &'m Metric,
    query: &str,
    opts: &QueryOptions,
) -> Option<&'m str> {
    let name = metric.view.as_deref()?;
    let own = ds.query_options();
    let same_reading = opts.graphs.is_none()
        && opts.reasoning.is_none()
        && opts.rdfs.is_some() == own.rdfs.is_some()
        && opts.default_graph_extra == own.default_graph_extra
        && opts
            .aggregate_errors
            .is_none_or(|a| Some(a) == own.aggregate_errors)
        && opts
            .union_default_graph
            .is_none_or(|u| u == snap.union_default_graph)
        && opts.views.is_some();
    if !same_reading || snap.commit != ds.head_commit().seq {
        return None;
    }
    let info = ds.views().get(name)?;
    let def = &info.definition;
    let holds = matches!(info.state, ViewState::Current | ViewState::Behind { .. })
        && def.query.as_deref() == Some(query)
        && def.principal.is_none()
        && matches!(def.mode, None | Some(ViewMode::Table))
        && metric
            .grain
            .iter()
            .chain(&metric.dimensions)
            .chain(&metric.measure)
            .all(|c| info.columns.contains(c));
    holds.then_some(name)
}

/// The terms of one result row by variable name.
type Row = Vec<(String, Term)>;

/// The rows of a SELECT result.
fn rows(r: &QueryResult) -> Result<Vec<Row>> {
    let decoded = r.rows()?;
    Ok(decoded
        .iter()
        .map(|row| {
            r.variables()
                .iter()
                .zip(row.values())
                .filter_map(|(name, term)| Some((name.clone(), term.as_ref()?.clone())))
                .collect()
        })
        .collect())
}

fn cell<'r>(row: &'r [(String, Term)], name: &str) -> Option<&'r Term> {
    row.iter().find(|(n, _)| n == name).map(|(_, t)| t)
}

fn count(row: &[(String, Term)], name: &str) -> u64 {
    match cell(row, name) {
        Some(Term::Literal(l)) => l.value().parse().unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once between the check and the values of the next evaluation.
    static AFTER_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// A metric's run with its dimensions and limit resolved.
struct Evaluation<'a> {
    run: &'a Run<'a>,
    metric: &'a Metric,
    by: Vec<&'a str>,
    limit: usize,
    snap: &'a Arc<Snapshot>,
    opts: &'a QueryOptions,
}

impl Evaluation<'_> {
    fn compiled(&self, text: Option<String>) -> Result<String> {
        text.ok_or_else(|| {
            crate::Error::invalid(format!("the metric '{}' does not compile", self.run.name))
        })
    }

    /// Check the facts of `source` and compute the values from them, one row past the
    /// limit when there are more.
    fn values(&self, source: Source<'_>) -> Result<Vec<Row>> {
        let query = &self.run.stored.definition.query;
        let check = self.compiled(self.metric.check_query(query, source, &self.by))?;
        let found = crate::sparql::query(self.snap.clone(), &check, self.opts)?;
        if let Some(row) = rows(&found)?.first() {
            return Err(unusable(self.run.name, self.metric, &self.by, row));
        }
        #[cfg(test)]
        if let Some(hook) = AFTER_CHECK.with_borrow_mut(Option::take) {
            hook();
        }
        let values =
            self.compiled(
                self.metric
                    .value_query(query, source, &self.by, self.limit + 1),
            )?;
        rows(&crate::sparql::query(
            self.snap.clone(),
            &values,
            self.opts,
        )?)
    }

    /// The name of the metric's view and the values read from it, or `None` when the
    /// facts must come from the query.
    ///
    /// Each read resolves the view by its name, so the reads count only when no view
    /// changed from before its definition was checked until after the last read. A view
    /// that was replaced, removed or suspended in between is left for the query, which
    /// needs nothing outside the snapshot.
    fn view_values(&self, ds: &Dataset) -> Result<Option<(&str, Vec<Row>)>> {
        let query = &self.run.stored.definition.query;
        let usable = || usable_view(ds, self.snap, self.metric, query, self.opts);
        // looking a view up can bring its settings up to date, which counts as a change
        if usable().is_none() {
            return Ok(None);
        }
        let views = ds.views();
        let epoch = views.definition_epoch();
        let Some(name) = usable() else {
            return Ok(None);
        };
        match self.values(Source::View(name)) {
            Ok(found) if views.definition_epoch() == epoch => Ok(Some((name, found))),
            // the query would run past the same limits
            Err(
                e @ (crate::Error::Timeout
                | crate::Error::Cancelled
                | crate::Error::BudgetExceeded(_)),
            ) => Err(e),
            // a refusal is repeated by the query if the facts deserve it
            Ok(_) | Err(_) => Ok(None),
        }
    }
}

/// Evaluate `run` on `snap` with the options `opts` of the caller, which carry its view of
/// the dataset, its budgets and the dataset's query defaults.
pub fn evaluate(
    ds: &Dataset,
    snap: &Arc<Snapshot>,
    run: &Run<'_>,
    opts: &QueryOptions,
) -> Result<Answer> {
    let def = &run.stored.definition;
    let Some(metric) = &def.metric else {
        return Err(crate::Error::invalid(format!(
            "'{}' is a stored query and not a metric",
            run.name
        )));
    };
    // a stored file can predate the rule, and a run can bring functions of its own
    check_stable(&def.query, opts.extensions.as_deref()).map_err(crate::Error::invalid)?;
    let by = metric.dimensions_of(run.by)?;
    let limit = run.limit.clamp(1, MAX_ROWS);
    let mut opts = opts.clone();
    opts.forbid_service = true;
    opts.default_graph_uris = Vec::new();
    opts.named_graph_uris = Vec::new();
    opts.initial_bindings = run.bindings.initial.clone();
    opts.list_bindings = run.bindings.lists.clone();
    // the queries of one run share its time and its budget of produced rows
    if let Some(t) = opts.timeout {
        let end = Instant::now() + t;
        opts.deadline = Some(opts.deadline.map_or(end, |d| d.min(end)));
    }
    opts.work.get_or_insert_with(Default::default);

    let evaluation = Evaluation {
        run,
        metric,
        by,
        limit,
        snap,
        opts: &opts,
    };
    let (view, mut found) = match evaluation.view_values(ds)? {
        Some((name, found)) => (Some(name), found),
        None => (None, evaluation.values(Source::Facts)?),
    };
    let by = &evaluation.by;
    let truncated = found.len() > limit;
    found.truncate(limit);

    let mut out = Vec::with_capacity(found.len());
    for row in &found {
        let mut dimensions = Map::new();
        for d in by {
            dimensions.insert(
                (*d).to_string(),
                cell(row, d).map_or(Value::Null, crate::sparql::results::term_json),
            );
        }
        let facts = count(row, crate::stored::metric::FACTS);
        // an average, a least or a greatest value of no facts is none
        let value = cell(row, crate::stored::metric::VALUE).filter(|_| {
            use crate::stored::metric::Aggregate as A;
            facts > 0 || matches!(metric.aggregate, A::Sum | A::Count)
        });
        let (value, datatype) = match value {
            Some(Term::Literal(l)) => (Value::from(l.value()), Value::from(l.datatype().as_str())),
            _ if facts > 0 => {
                return Err(error(
                    "metric-measure",
                    format!("the metric '{}' has no value for its facts", run.name),
                ));
            }
            _ => (Value::Null, Value::Null),
        };
        out.push(json!({
            "dimensions": dimensions,
            "value": value,
            "datatype": datatype,
            "facts": facts,
        }));
    }
    let version = &run.stored.version;
    let mut j = json!({
        "metric": run.name,
        "version": version.version,
        "digest": version.digest,
        "status": metric.status,
        "commit": snap.commit,
        "aggregate": metric.aggregate,
        "unit": metric.unit,
        "measure": metric.measure,
        "grain": metric.grain,
        "fanOut": metric.fan_out,
        "by": by,
        "rows": out,
        "truncated": truncated,
        "source": if view.is_some() { "view" } else { "facts" },
        // the value of a caller that reads some graphs only is of those graphs
        "restricted": opts.graphs.is_some(),
    });
    if let Some(v) = view {
        j["view"] = v.into();
    }
    if !run.bindings.initial.is_empty() {
        j["parameters"] = run
            .bindings
            .initial
            .iter()
            .map(|(n, t)| (n.clone(), Value::from(t.to_string())))
            .collect::<Map<_, _>>()
            .into();
    }
    Ok(Answer {
        json: j,
        query: evaluation.compiled(metric.value_query(&def.query, Source::Facts, by, limit))?,
    })
}

/// The refusal of a run whose check query found `row`.
fn unusable(name: &str, metric: &Metric, by: &[&str], row: &[(String, Term)]) -> crate::Error {
    let fact = metric
        .grain
        .iter()
        .map(|g| match cell(row, g) {
            Some(t) => format!("?{g} = {t}"),
            None => format!("?{g} unbound"),
        })
        .collect::<Vec<_>>()
        .join(", ");
    if metric.grain.iter().any(|g| cell(row, g).is_none()) {
        return error(
            "metric-grain",
            format!("the metric '{name}' has a fact without its whole grain ({fact})"),
        );
    }
    if count(row, crate::stored::metric::BAD) > 0 {
        return error(
            "metric-measure",
            format!("the metric '{name}' has a fact whose measure is not a number ({fact})"),
        );
    }
    let n = count(row, crate::stored::metric::ROWS);
    let groups = if by.is_empty() {
        "without dimensions".to_string()
    } else {
        format!("by {}", by.join(", "))
    };
    error(
        "metric-fan-out",
        format!("the metric '{name}' {groups} would count one fact {n} times ({fact})"),
    )
}

#[cfg(test)]
mod tests;
