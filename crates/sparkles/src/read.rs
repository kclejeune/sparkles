//! Reusable parsed queries and reads pinned to a physical dataset state.
use crate::history::{At, HistoryOptions};
use crate::prepared::{QueryMetadata, inspect_sse, promote_graph_bindings};
use crate::sparql::{self, CursorOptions, ExecutionMode, ParsedQuery, QueryExecution, QueryKind};
use crate::{Dataset, Error, QueryRequest, Result};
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
    order: Option<String>,
}

impl PreparedQuery {
    pub fn parse(text: &str, base: Option<&str>, prefixes: &[(String, String)]) -> Result<Self> {
        let parsed = ParsedQuery::parse(text, base, prefixes)?;
        let sse = sparql::depth::with_stack(parsed.depth(), || parsed.query().to_sse());
        let metadata = inspect_sse(&sse, text);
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
            order,
        })))
    }

    pub fn metadata(&self) -> &QueryMetadata {
        &self.0.metadata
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
        let prepared = &self.0;
        let mut opts = snapshot.ds.with_query_defaults(request.options());
        for name in opts
            .initial_bindings
            .iter()
            .map(|(v, _)| v)
            .chain(opts.list_bindings.iter().map(|(v, _)| v))
        {
            if !prepared.metadata.parameters.contains(name) {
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
            listed = prepared.parsed.reparse_listed(
                &prepared.text,
                prepared.base.as_deref(),
                &prepared.prefixes,
                &opts.list_bindings,
            )?;
            opts.to_mut().list_bindings.clear();
            (&listed, started.elapsed().as_secs_f64() * 1000.0)
        };
        sparql::query_execution_parsed(
            snapshot.snap.clone(),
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
