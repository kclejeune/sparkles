//! Prepared queries and their results (`FfiQuery`).

use crate::encode::{self, Item, Reader, RowWriter, TermTable};
use crate::error::{ErrorKind, FfiError, FfiResult};
use crate::labels::Labels;
use crate::read::Batch;
use oxrdf::Term;
use parking_lot::Mutex;
use sparkles::sparql::{QueryKind, QueryOptions, QueryResult};
use sparkles::store::Snapshot;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

type ParsedExecutor =
    Arc<dyn Fn(Arc<Snapshot>, &QueryOptions) -> sparkles::Result<QueryResult> + Send + Sync>;

struct QueryMetadata {
    kind: FfiQueryKind,
    variables: Vec<String>,
    parameters: Vec<String>,
}

fn inspect_canonical(canonical: &str, original: &str) -> QueryMetadata {
    let body = strip_leading_base(canonical);
    let kind = if starts_keyword(body, "SELECT") {
        FfiQueryKind::Select
    } else if starts_keyword(body, "ASK") {
        FfiQueryKind::Ask
    } else if starts_keyword(body, "CONSTRUCT") {
        FfiQueryKind::Construct
    } else if starts_keyword(body, "DESCRIBE") {
        FfiQueryKind::Describe
    } else {
        FfiQueryKind::Select
    };
    let parameters = extract_variables(canonical);
    let variables = if kind == FfiQueryKind::Select {
        extract_select_variables(body, original, &parameters)
    } else {
        Vec::new()
    };
    QueryMetadata {
        kind,
        variables,
        parameters,
    }
}

fn strip_leading_base(s: &str) -> &str {
    let mut rest = s.trim_start();
    while starts_keyword(rest, "BASE") || starts_keyword(rest, "PREFIX") {
        if let Some(pos) = rest.find('\n') {
            rest = rest[pos + 1..].trim_start();
        } else {
            break;
        }
    }
    rest
}

fn starts_keyword(s: &str, kw: &str) -> bool {
    s.len() >= kw.len()
        && s[..kw.len()].eq_ignore_ascii_case(kw)
        && s.as_bytes()
            .get(kw.len())
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
}

fn is_var_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn extract_variables(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'<' => {
                let mut j = i + 1;
                let mut closed = false;
                while j < bytes.len() {
                    let b = bytes[j];
                    if b == b'>' {
                        closed = true;
                        j += 1;
                        break;
                    }
                    if b.is_ascii_whitespace() || b == b'<' || b == b'"' {
                        break;
                    }
                    j += 1;
                }
                i = if closed { j } else { i + 1 };
            }
            b'"' | b'\'' => {
                let q = bytes[i];
                let triple = bytes.get(i..i + 3) == Some(&[q, q, q]);
                i += if triple { 3 } else { 1 };
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if triple {
                        if bytes.get(i..i + 3) == Some(&[q, q, q]) {
                            i += 3;
                            break;
                        }
                    } else if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'?' | b'$' => {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && is_var_char(bytes[end]) {
                    end += 1;
                }
                if end > start {
                    let name = &text[start..end];
                    if seen.insert(name.to_owned()) {
                        out.push(name.to_owned());
                    }
                    i = end;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

fn is_select_star(original: &str) -> bool {
    let body = strip_leading_base(original);
    if !starts_keyword(body, "SELECT") {
        return false;
    }
    let mut rest = body["SELECT".len()..].trim_start();
    if starts_keyword(rest, "DISTINCT") {
        rest = rest["DISTINCT".len()..].trim_start();
    } else if starts_keyword(rest, "REDUCED") {
        rest = rest["REDUCED".len()..].trim_start();
    }
    rest.starts_with('*')
}

fn extract_select_variables(body: &str, original: &str, all_vars: &[String]) -> Vec<String> {
    if is_select_star(original) {
        let orig = extract_variables(original);
        return if orig.is_empty() {
            all_vars.to_vec()
        } else {
            orig
        };
    }
    let mut rest = body["SELECT".len()..].trim_start();
    if starts_keyword(rest, "DISTINCT") {
        rest = rest["DISTINCT".len()..].trim_start();
    } else if starts_keyword(rest, "REDUCED") {
        rest = rest["REDUCED".len()..].trim_start();
    }
    let mut header_end = rest.len();
    let mut depth = 0usize;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'{' if depth == 0 => {
                header_end = i;
                break;
            }
            _ if depth == 0 => {
                let tail = &rest[i..];
                if (i == 0 || !is_var_char(bytes[i - 1]))
                    && (starts_keyword(tail, "WHERE") || starts_keyword(tail, "FROM"))
                {
                    header_end = i;
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let header = rest[..header_end].trim();
    let mut vars = Vec::new();
    let mut seen = HashSet::new();
    let mut pos = 0;
    let hbytes = header.as_bytes();
    while pos < hbytes.len() {
        if hbytes[pos] == b'(' {
            let start = pos;
            let mut d = 1usize;
            pos += 1;
            while pos < hbytes.len() && d > 0 {
                if hbytes[pos] == b'(' {
                    d += 1;
                } else if hbytes[pos] == b')' {
                    d -= 1;
                }
                pos += 1;
            }
            let expr = &header[start..pos];
            if let Some(last) = extract_variables(expr).into_iter().last()
                && seen.insert(last.clone())
            {
                vars.push(last);
            }
        } else if matches!(hbytes[pos], b'?' | b'$') {
            let start = pos + 1;
            let mut end = start;
            while end < hbytes.len() && is_var_char(hbytes[end]) {
                end += 1;
            }
            if end > start {
                let name = header[start..end].to_owned();
                if seen.insert(name.clone()) {
                    vars.push(name);
                }
            }
            pos = end;
        } else {
            pos += 1;
        }
    }
    vars
}

fn promote_graph_bindings(opts: &QueryOptions) -> QueryOptions {
    let mut out = opts.clone();
    let mut kept = Vec::new();
    for (name, term) in std::mem::take(&mut out.initial_bindings) {
        if matches!(term, Term::NamedNode(_) | Term::Literal(_)) {
            out.list_bindings.push((name, vec![term]));
        } else {
            kept.push((name, term));
        }
    }
    out.initial_bindings = kept;
    out
}

pub use sparkles::reasoning::INFERRED_GRAPH;

/// Rows of a later batch at most, and its size in bytes at most.
const MAX_ROWS: u32 = 1 << 16;
const MAX_BATCH_BYTES: usize = 1 << 20;
/// The rows of a cursor batch that automatic execution reads, as the server's cursors.
const CURSOR_ROWS: usize = 4096;

/// The options of one query or update.
#[derive(uniffi::Record)]
pub struct QueryOpts {
    pub base_iri: Option<String>,
    /// overrides the store's union default graph for this request
    pub union_default_graph: Option<bool>,
    /// merge the reasoner's `urn:x-sparkles:inferred` graph into the default graph
    pub include_inferred: bool,
    pub timeout_ms: Option<u64>,
    pub max_rows: Option<u64>,
    pub max_memory_bytes: Option<u64>,
    pub max_rows_produced: Option<u64>,
    /// run SERVICE clauses
    pub allow_service: bool,
    /// SERVICE and remote `LOAD` may reach loopback and private addresses (Jena's
    /// behaviour); false applies the server's rules
    pub allow_private_network: bool,
    /// pre-bound variables: the names, and their values as one batch of terms in the same
    /// order (tag 0 leaves a variable unbound)
    pub binding_names: Vec<String>,
    pub binding_values: Vec<u8>,
    /// neither read nor write the result cache
    pub no_cache: bool,
    /// how aggregates treat errors: `jena`, `sparkles` or `spec` (`None`: the
    /// dataset's setting)
    pub aggregate_errors: Option<String>,
}

impl QueryOpts {
    /// The engine's options, with `cancel` as the cancellation flag.
    pub fn to_options(&self, labels: &Labels, cancel: Arc<AtomicBool>) -> FfiResult<QueryOptions> {
        let mut o = QueryOptions {
            base_iri: self.base_iri.clone(),
            union_default_graph: self.union_default_graph,
            allow_service: self.allow_service,
            cancel: Some(cancel),
            no_cache: self.no_cache,
            ..Default::default()
        };
        sparkles::Budgets {
            timeout: self.timeout_ms.map(Duration::from_millis),
            max_rows: self.max_rows.map(|m| m as usize),
            max_memory_bytes: self.max_memory_bytes,
            max_rows_produced: self.max_rows_produced,
            max_spill_bytes: None,
        }
        .apply(&mut o);
        o.outbound.allow_private = self.allow_private_network;
        o.aggregate_errors = self
            .aggregate_errors
            .as_deref()
            .map(str::parse)
            .transpose()?;
        if self.include_inferred {
            o.default_graph_extra = vec![INFERRED_GRAPH.to_string()];
        }
        if !self.binding_names.is_empty() {
            labels.with(|resolve, _| -> FfiResult<()> {
                let mut r = Reader::new(&self.binding_values, resolve);
                for name in &self.binding_names {
                    if let Item::Term(t) = r.item()? {
                        o.initial_bindings
                            .push((name.trim_start_matches(['?', '$']).to_string(), t));
                    }
                }
                Ok(())
            })?;
        }
        Ok(o)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FfiQueryKind {
    Select,
    Ask,
    Construct,
    Describe,
}

#[derive(Clone, Debug, Default, uniffi::Record)]
pub struct Timing {
    pub parse_ms: f64,
    pub plan_ms: f64,
    pub exec_ms: f64,
    pub total_ms: f64,
}

/// What `execute` returns: the query's form, its variables (SELECT) or the answer (ASK),
/// the first batch of rows, and whether more follow. CONSTRUCT and DESCRIBE give quads
/// in four columns, the graph first.
#[derive(Debug, uniffi::Record)]
pub struct Execution {
    pub kind: FfiQueryKind,
    pub variables: Vec<String>,
    pub boolean: bool,
    pub batch: Vec<u8>,
    pub done: bool,
    pub timing: Timing,
}

enum Rows {
    Select(Box<QueryResult>, TermTable<u64>),
    /// the solutions of a SELECT that automatic execution streams
    Cursor(Box<crate::FfiSelectCursor>, TermTable<u64>),
    /// CONSTRUCT and DESCRIBE quads; `None` keys the default graph
    Quads(Vec<(Option<Term>, [Term; 3])>, TermTable<Option<Term>>),
}

struct State {
    rows: Rows,
    pos: usize,
}

/// A prepared query and, once executed, its result table. `cancel` works from any
/// thread while `execute` runs on another.
#[derive(uniffi::Object)]
pub struct FfiQuery {
    snap: Arc<Snapshot>,
    text: String,
    opts: QueryOptions,
    cancel: Arc<AtomicBool>,
    labels: Labels,
    term_cache: usize,
    state: Mutex<Option<State>>,
    executed: AtomicBool,
    cursor_allowed: bool,
    executor: Option<ParsedExecutor>,
    parsed_kind: Option<FfiQueryKind>,
}

impl FfiQuery {
    pub fn prepare(
        snap: Arc<Snapshot>,
        text: String,
        opts: &QueryOpts,
        dataset: &sparkles::Dataset,
        labels: Labels,
        term_cache: usize,
    ) -> FfiResult<FfiQuery> {
        let cancel = Arc::new(AtomicBool::new(false));
        let include_inferred = opts.include_inferred;
        let opts = opts.to_options(&labels, cancel.clone())?;
        let mut applied = dataset.with_query_defaults(&opts).into_owned();
        if !include_inferred {
            applied.default_graph_extra.clear();
        }
        let opts = applied;
        Ok(FfiQuery {
            snap,
            text,
            opts,
            cancel,
            labels,
            term_cache,
            state: Mutex::new(None),
            executed: AtomicBool::new(false),
            cursor_allowed: true,
            executor: None,
            parsed_kind: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn from_plan(
        snap: Arc<Snapshot>,
        text: String,
        opts: QueryOptions,
        cancel: Arc<AtomicBool>,
        labels: Labels,
        term_cache: usize,
        cursor_allowed: bool,
        executor: ParsedExecutor,
        parsed_kind: FfiQueryKind,
    ) -> FfiQuery {
        FfiQuery {
            snap,
            text,
            opts,
            cancel,
            labels,
            term_cache,
            state: Mutex::new(None),
            executed: AtomicBool::new(false),
            cursor_allowed,
            executor: Some(executor),
            parsed_kind: Some(parsed_kind),
        }
    }

    pub(crate) fn forbid_cursor(&mut self) {
        self.cursor_allowed = false;
    }

    /// Whether the rows still to come are read from a cursor.
    #[cfg(test)]
    pub(crate) fn streams(&self) -> bool {
        self.state
            .lock()
            .as_ref()
            .is_some_and(|st| matches!(st.rows, Rows::Cursor(..)))
    }

    /// The execution of a materialized result, with its first `first_rows` rows.
    fn finish(&self, r: QueryResult, first_rows: u32) -> FfiResult<Execution> {
        let t = &r.timing;
        let timing = Timing {
            parse_ms: t.parse_ms,
            plan_ms: t.plan_ms,
            exec_ms: t.exec_ms,
            total_ms: t.total_ms,
        };
        let kind = match r.kind {
            QueryKind::Select => FfiQueryKind::Select,
            QueryKind::Ask => FfiQueryKind::Ask,
            QueryKind::Construct => FfiQueryKind::Construct,
            QueryKind::Describe => FfiQueryKind::Describe,
        };
        let variables = r.variables().to_vec();
        let boolean = r.boolean;
        let rows = match r.kind {
            QueryKind::Ask => {
                return Ok(Execution {
                    kind,
                    variables,
                    boolean,
                    batch: encode::empty_batch(0),
                    done: true,
                    timing,
                });
            }
            QueryKind::Select => Rows::Select(Box::new(r), TermTable::new(self.term_cache)),
            QueryKind::Construct | QueryKind::Describe => {
                // The binding keeps application copies of the result's graph.
                let mut q: Vec<(Option<Term>, [Term; 3])> = r
                    .triples()
                    .iter()
                    .cloned()
                    .map(|t| (None, [t.subject.into(), t.predicate.into(), t.object]))
                    .collect();
                q.extend(r.quads().iter().cloned().map(|q| {
                    let g: Option<Term> = match q.graph_name {
                        oxrdf::GraphName::DefaultGraph => None,
                        oxrdf::GraphName::NamedNode(n) => Some(n.into()),
                        oxrdf::GraphName::BlankNode(b) => Some(b.into()),
                    };
                    (g, [q.subject.into(), q.predicate.into(), q.object])
                }));
                Rows::Quads(q, TermTable::new(self.term_cache))
            }
        };
        let mut st = State { rows, pos: 0 };
        let batch = self.batch(&mut st, first_rows)?;
        let done = !Self::remaining(&st);
        if !done {
            *self.state.lock() = Some(st);
        }
        Ok(Execution {
            kind,
            variables,
            boolean,
            batch,
            done,
            timing,
        })
    }

    fn batch(&self, st: &mut State, max: u32) -> FfiResult<Vec<u8>> {
        let max = max.clamp(1, MAX_ROWS) as usize;
        self.labels.with(|_, label| match &mut st.rows {
            Rows::Select(r, table) => {
                let view = r.table();
                let cols = view.width();
                let n = view.len();
                let mut w = RowWriter::new(table, cols as u16);
                let mut row = vec![0u32; cols];
                // A decoding refusal, such as the result's memory budget or its
                // cancellation, ends the batch with that error.
                let mut failed = None;
                while st.pos < n && (w.rows() as usize) < max && w.bytes() < MAX_BATCH_BYTES {
                    let i = st.pos;
                    for (c, cell) in row.iter_mut().enumerate() {
                        let id = view.get(i, c)?;
                        *cell = if id.is_undef() {
                            0
                        } else {
                            w.cell(
                                id.0,
                                || match r.term(id) {
                                    Ok(term) => term.map(|t| t.as_term().clone()),
                                    Err(error) => {
                                        failed = Some(error);
                                        None
                                    }
                                },
                                label,
                            )
                        };
                        if let Some(error) = failed.take() {
                            return Err(error.into());
                        }
                    }
                    w.push_row(&row);
                    st.pos += 1;
                }
                Ok(w.finish())
            }
            Rows::Quads(quads, table) => {
                let mut w = RowWriter::new(table, 4);
                while st.pos < quads.len()
                    && (w.rows() as usize) < max
                    && w.bytes() < MAX_BATCH_BYTES
                {
                    let (g, [s, p, o]) = &quads[st.pos];
                    let gc = match g {
                        None => w.default_graph(None),
                        Some(g) => w.cell(Some(g.clone()), || Some(g.clone()), label),
                    };
                    let sc = w.cell(Some(s.clone()), || Some(s.clone()), label);
                    let pc = w.cell(Some(p.clone()), || Some(p.clone()), label);
                    let oc = w.cell(Some(o.clone()), || Some(o.clone()), label);
                    w.push_row(&[gc, sc, pc, oc]);
                    st.pos += 1;
                }
                Ok(w.finish())
            }
            // next_batch reads a cursor itself
            Rows::Cursor(..) => Ok(encode::empty_batch(0)),
        })
    }

    fn remaining(st: &State) -> bool {
        match &st.rows {
            Rows::Select(r, _) => st.pos < r.table().len(),
            Rows::Quads(q, _) => st.pos < q.len(),
            Rows::Cursor(..) => true,
        }
    }
}

#[uniffi::export]
impl FfiQuery {
    /// Open an opt-in SELECT cursor without executing the whole result. The
    /// prepared query's snapshot, defaults, bindings and cancellation are reused.
    pub fn open_cursor(
        &self,
        batch_rows: u32,
        batch_bytes: u64,
        allow_materialization: bool,
    ) -> FfiResult<Arc<crate::FfiSelectCursor>> {
        if !self.cursor_allowed {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "finish the transaction before opening a streaming cursor",
            ));
        }
        if self.executed.swap(true, Ordering::SeqCst) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "the query has been executed already",
            ));
        }
        let options = sparkles::sparql::CursorOptions {
            batch_rows: batch_rows as usize,
            batch_bytes: batch_bytes
                .try_into()
                .map_err(|_| FfiError::new(ErrorKind::Invalid, "batch_bytes is too large"))?,
            fallback: if allow_materialization {
                sparkles::sparql::FallbackPolicy::AllowMaterialization
            } else {
                sparkles::sparql::FallbackPolicy::RejectMaterialization
            },
        };
        let cursor =
            sparkles::sparql::select_cursor(self.snap.clone(), &self.text, &self.opts, &options)?;
        Ok(Arc::new(crate::FfiSelectCursor::new(
            cursor,
            self.labels.clone(),
            self.cancel.clone(),
        )))
    }
    /// Run the query and return the first `first_rows` rows. The result table is freed
    /// in the same call when no rows remain.
    pub fn execute(&self, first_rows: u32) -> FfiResult<Execution> {
        if self.executed.swap(true, Ordering::SeqCst) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "the query has been executed already",
            ));
        }
        if self.cancel.load(Ordering::Relaxed) {
            return Err(sparkles::Error::Cancelled.into());
        }
        let r = if let Some(executor) = &self.executor {
            if matches!(
                self.parsed_kind,
                Some(FfiQueryKind::Construct | FfiQueryKind::Describe)
            ) && !self.opts.initial_bindings.is_empty()
            {
                let promoted = promote_graph_bindings(&self.opts);
                sparkles::sparql::query(self.snap.clone(), &self.text, &promoted)?
            } else {
                let mut res = executor(self.snap.clone(), &self.opts)?;
                if res.kind == QueryKind::Select {
                    sparkles::sparql::select_star_order(&self.text, &mut res)?;
                }
                res
            }
        } else {
            sparkles::sparql::query(self.snap.clone(), &self.text, &self.opts)?
        };
        self.finish(r, first_rows)
    }

    /// Run the query as `execute` does, or in [`ExecutionMode::Auto`] when `auto` is set
    /// and the query is outside a write transaction. Automatic execution streams the plans
    /// that measured faster as cursors, and `next_batch` then reads the cursor, so a
    /// failure can come from a later batch as well as from this call.
    ///
    /// [`ExecutionMode::Auto`]: sparkles::sparql::ExecutionMode::Auto
    pub fn execute_with(&self, first_rows: u32, auto: bool) -> FfiResult<Execution> {
        // `auto` is the binding's default rather than a request, so a write transaction
        // runs the query eagerly instead of refusing it
        use sparkles::sparql::{Consumer, ExecutionMode};
        let mode = sparkles::sparql::choose_execution(&Consumer {
            default: if auto {
                ExecutionMode::Auto
            } else {
                ExecutionMode::Eager
            },
            in_transaction: !self.cursor_allowed,
            ..Consumer::default()
        })
        .map_err(|e| FfiError::new(ErrorKind::Invalid, e.message()))?;
        if mode == ExecutionMode::Eager {
            return self.execute(first_rows);
        }
        if self.executed.swap(true, Ordering::SeqCst) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "the query has been executed already",
            ));
        }
        if self.cancel.load(Ordering::Relaxed) {
            return Err(sparkles::Error::Cancelled.into());
        }
        let options = sparkles::sparql::CursorOptions {
            batch_rows: CURSOR_ROWS,
            batch_bytes: MAX_BATCH_BYTES,
            fallback: sparkles::sparql::FallbackPolicy::AllowMaterialization,
        };
        let execution = sparkles::sparql::query_execution(
            self.snap.clone(),
            &self.text,
            &self.opts,
            &options,
            mode,
        )?;
        match execution {
            sparkles::sparql::QueryExecution::Select(cursor) => {
                let cursor =
                    crate::FfiSelectCursor::new(*cursor, self.labels.clone(), self.cancel.clone());
                let variables = cursor.variables();
                // the batches share one dictionary, as an eager result's do
                let mut table = TermTable::new(self.term_cache);
                let first = cursor.fill(first_rows, Some(&mut table))?;
                if !first.done {
                    *self.state.lock() = Some(State {
                        rows: Rows::Cursor(Box::new(cursor), table),
                        pos: 0,
                    });
                }
                Ok(Execution {
                    kind: FfiQueryKind::Select,
                    variables,
                    boolean: false,
                    batch: first.batch,
                    done: first.done,
                    timing: Timing::default(),
                })
            }
            sparkles::sparql::QueryExecution::Eager(result) => {
                self.finish(result.into_result(), first_rows)
            }
            sparkles::sparql::QueryExecution::Ask(result) => {
                self.finish(result.into_result(), first_rows)
            }
            sparkles::sparql::QueryExecution::Graph(_) => Err(FfiError::new(
                ErrorKind::Invalid,
                "automatic execution returned a graph cursor",
            )),
        }
    }

    /// The next batch of up to `max_rows` rows (fewer when the batch reaches 1 MiB). Only
    /// a query that `execute_with` streams can fail here, and its rows then end.
    pub fn next_batch(&self, max_rows: u32) -> FfiResult<Batch> {
        let mut guard = self.state.lock();
        let Some(st) = guard.as_mut() else {
            return Ok(Batch {
                batch: encode::empty_batch(0),
                done: true,
            });
        };
        if let Rows::Cursor(cursor, table) = &mut st.rows {
            let batch = cursor.fill(max_rows, Some(table));
            if !matches!(&batch, Ok(b) if !b.done) {
                *guard = None;
            }
            return batch;
        }
        let batch = match self.batch(st, max_rows) {
            Ok(batch) => batch,
            Err(error) => {
                *guard = None;
                return Err(error);
            }
        };
        let done = !Self::remaining(st);
        if done {
            *guard = None;
        }
        Ok(Batch { batch, done })
    }

    /// Ask a running `execute` to stop; it fails with `Cancelled`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Free the result table.
    pub fn release(&self) {
        *self.state.lock() = None;
    }
}

/// A reusable pre-parsed SPARQL query plan (spec X10 §7.3 / P04 item 32).
///
/// Parses and validates the query once; each `bind*` call produces an [`FfiQuery`]
/// bound to a snapshot and optional parameter values without re-parsing the SPARQL text.
#[derive(uniffi::Object)]
pub struct FfiPlan {
    ds: Arc<crate::Inner>,
    text: String,
    base_opts: QueryOptions,
    kind: FfiQueryKind,
    variables: Vec<String>,
    parameters: Vec<String>,
    parameter_set: HashSet<String>,
    executor: ParsedExecutor,
}

impl FfiPlan {
    pub(crate) fn new(ds: Arc<crate::Inner>, text: String, options: &QueryOpts) -> FfiResult<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let labels = ds.labels();
        let include_inferred = options.include_inferred;
        let opts = options.to_options(&labels, cancel)?;
        let mut base_opts = ds.ds.with_query_defaults(&opts).into_owned();
        if !include_inferred {
            base_opts.default_graph_extra.clear();
        }
        base_opts.initial_bindings.clear();
        base_opts.list_bindings.clear();

        let parsed = sparkles::sparql::parse_query(
            &text,
            base_opts.base_iri.as_deref(),
            &base_opts.prefixes,
        )?;
        let canonical = parsed.to_string();
        let meta = inspect_canonical(&canonical, &text);
        let parameter_set: HashSet<String> = meta.parameters.iter().cloned().collect();
        let executor: ParsedExecutor =
            Arc::new(move |snap, opts| sparkles::sparql::execute_query(snap, &parsed, opts, 0.0));
        Ok(Self {
            ds,
            text,
            base_opts,
            kind: meta.kind,
            variables: meta.variables,
            parameters: meta.parameters,
            parameter_set,
            executor,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_on(
        &self,
        snap: Arc<Snapshot>,
        labels: Labels,
        cursor_allowed: bool,
        binding_names: &[String],
        binding_values: &[u8],
        timeout_ms: Option<u64>,
        max_rows: Option<u64>,
    ) -> FfiResult<Arc<FfiQuery>> {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut opts = self.base_opts.clone();
        opts.cancel = Some(cancel.clone());
        if let Some(ms) = timeout_ms {
            opts.timeout = Some(Duration::from_millis(ms));
        }
        if let Some(rows) = max_rows {
            opts.max_rows = Some(rows as usize);
        }
        if !binding_names.is_empty() {
            labels.with(|resolve, _| -> FfiResult<()> {
                let mut r = Reader::new(binding_values, resolve);
                for raw in binding_names {
                    let name = raw.trim_start_matches(['?', '$']);
                    if !self.parameter_set.contains(name) {
                        return Err(FfiError::new(
                            ErrorKind::Invalid,
                            format!(
                                "binding variable '?{name}' is not mentioned in the prepared query"
                            ),
                        ));
                    }
                    if let Item::Term(t) = r.item()? {
                        opts.initial_bindings.push((name.to_owned(), t));
                    }
                }
                Ok(())
            })?;
        }
        Ok(Arc::new(FfiQuery::from_plan(
            snap,
            self.text.clone(),
            opts,
            cancel,
            labels,
            self.ds.term_cache(),
            cursor_allowed,
            self.executor.clone(),
            self.kind,
        )))
    }
}

#[uniffi::export]
impl FfiPlan {
    pub fn kind(&self) -> FfiQueryKind {
        self.kind
    }

    pub fn text(&self) -> String {
        self.text.clone()
    }

    pub fn variables(&self) -> Vec<String> {
        self.variables.clone()
    }

    pub fn parameters(&self) -> Vec<String> {
        self.parameters.clone()
    }

    /// Bind parameters and prepare execution against the dataset's current head snapshot.
    pub fn bind(
        &self,
        binding_names: Vec<String>,
        binding_values: Vec<u8>,
        timeout_ms: Option<u64>,
        max_rows: Option<u64>,
    ) -> FfiResult<Arc<FfiQuery>> {
        self.bind_on(
            self.ds.ds.snapshot(),
            self.ds.labels(),
            true,
            &binding_names,
            &binding_values,
            timeout_ms,
            max_rows,
        )
    }

    /// Bind parameters and prepare execution against a pinned read transaction's snapshot.
    pub fn bind_read(
        &self,
        txn: Arc<crate::FfiReadTxn>,
        binding_names: Vec<String>,
        binding_values: Vec<u8>,
        timeout_ms: Option<u64>,
        max_rows: Option<u64>,
    ) -> FfiResult<Arc<FfiQuery>> {
        if !Arc::ptr_eq(&self.ds, &txn.ds) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "read transaction belongs to a different dataset",
            ));
        }
        self.bind_on(
            txn.snap.clone(),
            txn.ds.labels(),
            true,
            &binding_names,
            &binding_values,
            timeout_ms,
            max_rows,
        )
    }

    /// Bind parameters and prepare execution against an active write transaction's view.
    pub fn bind_write(
        &self,
        txn: Arc<crate::FfiWriteTxn>,
        binding_names: Vec<String>,
        binding_values: Vec<u8>,
        timeout_ms: Option<u64>,
        max_rows: Option<u64>,
    ) -> FfiResult<Arc<FfiQuery>> {
        if !Arc::ptr_eq(&self.ds, &txn.ds) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "write transaction belongs to a different dataset",
            ));
        }
        let snap = txn.view()?;
        self.bind_on(
            snap,
            txn.labels(),
            false,
            &binding_names,
            &binding_values,
            timeout_ms,
            max_rows,
        )
    }
}
