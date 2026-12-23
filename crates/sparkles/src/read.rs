//! Reusable parsed queries and reads pinned to a physical dataset state.
use crate::history::{At, HistoryOptions};
use crate::prepared::{QueryMetadata, inspect_sse_indexed, promote_graph_bindings};
use crate::sparql::{self, CursorOptions, ExecutionMode, ParsedQuery, QueryExecution, QueryKind};
use crate::{Dataset, Error, QueryRequest, Result};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

/// A read-only handle to one physical state. Later writes and branch renames do
/// not retarget it. Each execution still supplies its own access policy.
#[derive(Clone)]
pub struct ReadSnapshot {
    pub(crate) ds: Dataset,
    pub(crate) snap: Arc<crate::store::Snapshot>,
}

impl Dataset {
    /// Pin the head of this dataset or branch.
    pub fn read_snapshot(&self) -> ReadSnapshot {
        ReadSnapshot {
            ds: self.clone(),
            snap: self.snapshot(),
        }
    }

    /// Resolve a historical selector once, including named snapshots.
    pub fn read_at(&self, at: &At, options: &HistoryOptions) -> Result<ReadSnapshot> {
        let (snap, _) = self.store().snapshot_at(at, options)?;
        Ok(ReadSnapshot {
            ds: self.clone(),
            snap,
        })
    }

    /// Parse once. The result holds no dataset or snapshot.
    pub fn prepare(&self, text: &str) -> Result<PreparedQuery> {
        PreparedQuery::parse(text, None, &[])
    }
}

impl ReadSnapshot {
    pub fn commit(&self) -> u64 {
        self.snap.commit
    }

    /// Execute query text on this state with the caller's controls.
    pub fn query(&self, text: &str, request: &QueryRequest) -> Result<sparql::QueryResult> {
        sparql::query(
            self.snap.clone(),
            text,
            &self.ds.with_query_defaults(request.options()),
        )
    }

    /// Pull a SELECT a batch at a time on this state.
    pub fn select_cursor(
        &self,
        text: &str,
        request: &QueryRequest,
        cursor: &CursorOptions,
    ) -> Result<sparql::QueryCursor> {
        sparql::select_cursor(
            self.snap.clone(),
            text,
            &self.ds.with_query_defaults(request.options()),
            cursor,
        )
    }

    /// Pull a CONSTRUCT or DESCRIBE a batch at a time on this state.
    pub fn graph_cursor(
        &self,
        text: &str,
        request: &QueryRequest,
        cursor: &CursorOptions,
    ) -> Result<sparql::GraphCursor> {
        sparql::graph_cursor(
            self.snap.clone(),
            text,
            &self.ds.with_query_defaults(request.options()),
            cursor,
        )
    }
}

/// Immutable algebra and projection. Each run plans against the supplied snapshot
/// with fresh bindings. The base and prefixes are fixed at preparation.
#[derive(Clone, Debug)]
pub struct PreparedQuery(Arc<Prepared>);

#[derive(Debug)]
struct Prepared {
    text: String,
    base: Option<String>,
    prefixes: Vec<(String, String)>,
    parsed: ParsedQuery,
    metadata: QueryMetadata,
    parameter_set: HashSet<String>,
    order: Option<String>,
    #[cfg(test)]
    parses: std::sync::atomic::AtomicUsize,
}

impl PreparedQuery {
    pub fn parse(text: &str, base: Option<&str>, prefixes: &[(String, String)]) -> Result<Self> {
        let parsed = ParsedQuery::parse(text, base, prefixes)?;
        let sse = sparql::depth::with_stack(parsed.depth(), || parsed.query().to_sse());
        let (metadata, parameter_set) = inspect_sse_indexed(&sse, text);
        // The parsed executor consults the source only for SELECT * order and
        // memory sizing. Keep comments and inner stars out of that decision.
        let order = (metadata.kind == QueryKind::Select && text.contains('*')).then(|| {
            let mut order = String::with_capacity(text.len());
            if crate::prepared::is_outer_select_star(text) {
                order.push_str("SELECT *");
                for name in &metadata.variables {
                    order.push_str(" ?");
                    order.push_str(name);
                }
            }
            order.extend(std::iter::repeat_n(
                ' ',
                text.len().saturating_sub(order.len()),
            ));
            order
        });
        Ok(Self(Arc::new(Prepared {
            text: text.to_owned(),
            base: base.map(str::to_owned),
            prefixes: prefixes.to_vec(),
            parsed,
            metadata,
            parameter_set,
            order,
            #[cfg(test)]
            parses: std::sync::atomic::AtomicUsize::new(1),
        })))
    }

    pub fn metadata(&self) -> &QueryMetadata {
        &self.0.metadata
    }

    /// Binding adapters check names before resolving selectors or decoding values.
    #[doc(hidden)]
    pub fn has_parameter(&self, name: &str) -> bool {
        self.0.parameter_set.contains(name)
    }

    pub fn text(&self) -> &str {
        &self.0.text
    }

    /// Reuse the parsed algebra except when VALUES must be inserted during parsing.
    pub fn execute(
        &self,
        snapshot: &ReadSnapshot,
        request: &QueryRequest,
        cursor: &CursorOptions,
        mode: ExecutionMode,
    ) -> Result<QueryExecution> {
        let started = Instant::now();
        self.execute_resolved(
            snapshot.snap.clone(),
            snapshot.ds.with_query_defaults(request.options()),
            cursor,
            mode,
            None,
            started,
        )
    }

    /// Internal binding bridge. The caller supplies the actual read or transaction
    /// snapshot and options with defaults already sampled for that read.
    #[doc(hidden)]
    pub fn execute_resolved(
        &self,
        snapshot: Arc<crate::store::Snapshot>,
        mut opts: std::borrow::Cow<'_, sparql::QueryOptions>,
        cursor: &CursorOptions,
        mode: ExecutionMode,
        expected: Option<QueryKind>,
        started: Instant,
    ) -> Result<QueryExecution> {
        let prepared = &self.0;
        for name in opts
            .initial_bindings
            .iter()
            .map(|(v, _)| v)
            .chain(opts.list_bindings.iter().map(|(v, _)| v))
        {
            if !self.has_parameter(name) {
                return Err(Error::invalid(format!("unknown prepared variable ?{name}")));
            }
        }
        if matches!(
            prepared.metadata.kind,
            QueryKind::Construct | QueryKind::Describe
        ) && !opts.initial_bindings.is_empty()
        {
            promote_graph_bindings(opts.to_mut());
        }
        let listed;
        let (parsed, parse_ms) = if opts.list_bindings.is_empty() {
            (&prepared.parsed, 0.0)
        } else {
            #[cfg(test)]
            prepared
                .parses
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            listed = prepared.parsed.reparse_listed(
                &prepared.text,
                prepared.base.as_deref(),
                &prepared.prefixes,
                &opts.list_bindings,
            )?;
            opts.to_mut().list_bindings.clear();
            (&listed, started.elapsed().as_secs_f64() * 1000.0)
        };
        // Match text cursors. Leading VALUES must parse successfully before
        // checking the form, and a wrong form must never reach the planner.
        let kind = prepared.metadata.kind;
        if expected.is_some_and(|expected| {
            kind != expected && !(expected == QueryKind::Construct && kind == QueryKind::Describe)
        }) {
            return Err(Error::Unsupported(format!(
                "a {expected:?} cursor requires a {expected:?} query"
            )));
        }
        sparql::query_execution_parsed(
            snapshot,
            parsed,
            prepared.order.as_deref().unwrap_or(&prepared.text),
            &opts,
            cursor,
            mode,
            started,
            parse_ms,
        )
    }

    /// Collect a fresh execution eagerly, including ASK and graph forms.
    pub fn query(
        &self,
        snapshot: &ReadSnapshot,
        request: &QueryRequest,
    ) -> Result<sparql::QueryResult> {
        let QueryExecution::Eager(answer) = self.execute(
            snapshot,
            request,
            &CursorOptions::default(),
            ExecutionMode::Eager,
        )?
        else {
            unreachable!()
        };
        Ok(answer.into_result())
    }
}

#[test]
fn only_values_insertion_reparses_a_prepared_read() -> Result<()> {
    use oxrdf::{NamedNode, Variable};
    use std::sync::atomic::Ordering;
    let ds = Dataset::memory();
    let snapshot = ds.read_snapshot();
    let name = Variable::new_unchecked("s");
    let iri = NamedNode::new_unchecked("urn:s");
    let scalar = QueryRequest::default().bind(name.clone(), iri.clone());
    let list = QueryRequest::default().bind_list(name, vec![iri.into()]);
    for (text, promote) in [
        ("SELECT * { ?s ?p ?o }", false),
        ("ASK { ?s ?p ?o }", false),
        ("CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }", true),
        ("DESCRIBE ?s WHERE { ?s ?p ?o }", true),
    ] {
        let query = ds.prepare(text)?;
        let mut count = 1;
        for mode in [
            ExecutionMode::Eager,
            ExecutionMode::Streaming,
            ExecutionMode::Auto,
        ] {
            for (request, listed) in [
                (&scalar, promote),
                (&list, true),
                (&QueryRequest::default(), false),
            ] {
                let mut execution =
                    query.execute(&snapshot, request, &CursorOptions::default(), mode)?;
                count += usize::from(listed);
                assert_eq!(query.0.parses.load(Ordering::Relaxed), count, "{text}");
                execution.close();
            }
        }
    }
    Ok(())
}
