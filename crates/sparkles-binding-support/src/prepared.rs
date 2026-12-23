//! Prepared execution after a binding has resolved its snapshot and read defaults.
use sparkles::sparql::{
    CursorOptions, ExecutionMode, GraphCursor, QueryCursor, QueryExecution, QueryKind,
    QueryOptions, QueryResult,
};
use sparkles::store::Snapshot;
use sparkles::{Error, PreparedQuery, Result};
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Instant;

/// Host adapters convert their numeric limits before constructing the shared
/// cursor policy. The engine checks positive limits in execution order.
pub fn cursor_options(
    batch_rows: usize,
    batch_bytes: usize,
    allow_materialization: bool,
) -> CursorOptions {
    use sparkles::sparql::FallbackPolicy;
    CursorOptions {
        batch_rows,
        batch_bytes,
        fallback: if allow_materialization {
            FallbackPolicy::AllowMaterialization
        } else {
            FallbackPolicy::RejectMaterialization
        },
    }
}

/// Validate before resolving selectors or decoding a parameter value. Bindings
/// report the same diagnostic through their own invalid-argument channels.
pub fn validate_parameter(query: &PreparedQuery, name: &str) -> std::result::Result<(), String> {
    if query.has_parameter(name) {
        Ok(())
    } else {
        Err(format!(
            "binding variable '?{name}' is not mentioned in the prepared query"
        ))
    }
}

pub fn execute(
    query: &PreparedQuery,
    snapshot: Arc<Snapshot>,
    options: &QueryOptions,
    cursor: &CursorOptions,
    mode: ExecutionMode,
) -> Result<QueryExecution> {
    query.execute_resolved(
        snapshot,
        Cow::Borrowed(options),
        cursor,
        mode,
        None,
        Instant::now(),
    )
}

pub fn eager(
    query: &PreparedQuery,
    snapshot: Arc<Snapshot>,
    options: &QueryOptions,
) -> Result<QueryResult> {
    execute(
        query,
        snapshot,
        options,
        &CursorOptions::default(),
        ExecutionMode::Eager,
    )?
    .collect()
}

/// Reject the wrong form before planning or running any part of the query.
fn cursor_for(
    query: &PreparedQuery,
    snapshot: Arc<Snapshot>,
    options: &QueryOptions,
    cursor: &CursorOptions,
    expected: QueryKind,
) -> Result<QueryExecution> {
    if cursor.batch_rows == 0 || cursor.batch_bytes == 0 {
        return Err(Error::invalid(
            "cursor batch rows and bytes must be positive",
        ));
    }
    query.execute_resolved(
        snapshot,
        Cow::Borrowed(options),
        cursor,
        ExecutionMode::Streaming,
        Some(expected),
        Instant::now(),
    )
}

pub fn select_cursor(
    query: &PreparedQuery,
    snapshot: Arc<Snapshot>,
    options: &QueryOptions,
    cursor: &CursorOptions,
) -> Result<QueryCursor> {
    match cursor_for(query, snapshot, options, cursor, QueryKind::Select)? {
        QueryExecution::Select(cursor) => Ok(*cursor),
        _ => unreachable!("streaming SELECT"),
    }
}

pub fn graph_cursor(
    query: &PreparedQuery,
    snapshot: Arc<Snapshot>,
    options: &QueryOptions,
    cursor: &CursorOptions,
) -> Result<GraphCursor> {
    match cursor_for(query, snapshot, options, cursor, QueryKind::Construct)? {
        QueryExecution::Graph(cursor) => Ok(*cursor),
        _ => unreachable!("streaming CONSTRUCT or DESCRIBE"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::Dataset;
    use sparkles::oxrdf::NamedNode;

    #[test]
    fn wide_parameter_index_accepts_every_name_and_rejects_unknowns() -> Result<()> {
        let names: Vec<_> = (0..1024).map(|i| format!("p{i}")).collect();
        let text = format!("SELECT ?{} WHERE {{}}", names.join(" ?"));
        let query = PreparedQuery::parse(&text, None, &[])?;
        assert_eq!(query.metadata().parameters, names);
        for name in &names {
            validate_parameter(&query, name).unwrap();
        }
        assert!(validate_parameter(&query, "p1024").is_err());

        let ds = Dataset::memory();
        let mut opts = ds.query_options();
        let value = NamedNode::new_unchecked("urn:value");
        opts.initial_bindings = names
            .into_iter()
            .map(|name| (name, value.clone().into()))
            .collect();
        opts.list_bindings.push(("p1024".into(), vec![]));
        assert!(
            eager(&query, ds.snapshot(), &opts)
                .is_err_and(|e| { e.to_string().contains("unknown prepared variable ?p1024") })
        );
        opts.list_bindings.clear();
        assert_eq!(eager(&query, ds.snapshot(), &opts)?.len(), 1);
        Ok(())
    }

    #[test]
    fn sampled_reads_reuse_algebra_and_preserve_the_supplied_snapshot() -> Result<()> {
        let ds = Dataset::memory();
        ds.update("INSERT DATA { <urn:a> <urn:p> 1 }")?;
        let snap = ds.snapshot();
        ds.update("DELETE WHERE { ?s ?p ?o }")?;
        let p = PreparedQuery::parse(
            "# ?a\n SELECT * WHERE { ?z ex:p ?a }",
            None,
            &[("ex".into(), "urn:".into())],
        )?;
        let mut options = ds.query_options();
        options.prefixes.push(("ex".into(), "urn:wrong:".into()));
        let term = NamedNode::new_unchecked("urn:a");
        options
            .initial_bindings
            .push(("z".into(), term.clone().into()));
        for mode in [
            ExecutionMode::Eager,
            ExecutionMode::Auto,
            ExecutionMode::Streaming,
        ] {
            let execution = execute(&p, snap.clone(), &options, &CursorOptions::default(), mode)?;
            assert_eq!(execution.stats().timing.parse_ms, 0.0);
            let answer = execution.collect()?;
            assert_eq!(answer.variables(), ["z", "a"]);
            assert_eq!(answer.len(), 1);
        }
        options.initial_bindings.clear();
        options
            .list_bindings
            .push(("z".into(), vec![term.clone().into(), term.into()]));
        let mut cursor = select_cursor(&p, snap, &options, &Default::default())?;
        assert_eq!(cursor.next_batch()?.unwrap().len(), 2);
        assert!(cursor.next_batch()?.is_none());
        assert_eq!(options.list_bindings.len(), 1);
        assert!(eager(&p, ds.snapshot(), &options)?.is_empty());
        Ok(())
    }
}
