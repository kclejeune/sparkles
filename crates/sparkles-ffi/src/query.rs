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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

pub(crate) struct NanosGuard<'a> {
    target: &'a AtomicU64,
    started: Instant,
}

impl<'a> NanosGuard<'a> {
    pub(crate) fn new(target: &'a AtomicU64) -> Self {
        Self {
            target,
            started: Instant::now(),
        }
    }
}

impl Drop for NanosGuard<'_> {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed().as_nanos().min(i64::MAX as u128) as u64;
        self.target.fetch_add(elapsed, Ordering::Relaxed);
    }
}

type ParsedExecutor =
    Arc<dyn Fn(Arc<Snapshot>, &QueryOptions) -> sparkles::Result<QueryResult> + Send + Sync>;

struct QueryMetadata {
    kind: FfiQueryKind,
    variables: Vec<String>,
    parameters: Vec<String>,
}

fn inspect_sse(sse: &str, original: &str) -> QueryMetadata {
    let tokens = tokenize_sse(sse);
    let mut parameters = Vec::new();
    let mut seen_params = HashSet::new();
    for tok in &tokens {
        if let SseTok::Var(name) = tok
            && seen_params.insert(name.clone())
        {
            parameters.push(name.clone());
        }
    }

    let (kind, mut variables) = inspect_outer_form(&tokens);
    if kind == FfiQueryKind::Select && is_outer_select_star(original) && variables.len() > 1 {
        reorder_select_star(original, &mut variables);
    }

    QueryMetadata {
        kind,
        variables,
        parameters,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SseTok {
    LParen,
    RParen,
    Var(String),
    Atom(String),
}

fn tokenize_sse(sse: &str) -> Vec<SseTok> {
    let mut out = Vec::new();
    let mut chars = sse.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch.is_whitespace() {
            continue;
        }
        match ch {
            '(' => out.push(SseTok::LParen),
            ')' => out.push(SseTok::RParen),
            '<' => {
                let rest = &sse[idx..];
                let op_len = if out.last() == Some(&SseTok::LParen) {
                    if rest.starts_with("<=")
                        && rest[2..]
                            .starts_with(|c: char| c.is_ascii_whitespace() || c == '(' || c == ')')
                    {
                        Some(2)
                    } else if rest[1..]
                        .starts_with(|c: char| c.is_ascii_whitespace() || c == '(' || c == ')')
                    {
                        Some(1)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(len) = op_len {
                    if len == 2 {
                        chars.next();
                    }
                    out.push(SseTok::Atom(sse[idx..idx + len].to_owned()));
                } else {
                    let mut end = idx + ch.len_utf8();
                    for (j, c) in chars.by_ref() {
                        end = j + c.len_utf8();
                        if c == '>' {
                            break;
                        }
                    }
                    out.push(SseTok::Atom(sse[idx..end].to_owned()));
                }
            }
            '"' => {
                let mut end = idx + ch.len_utf8();
                let mut escaped = false;
                for (j, c) in chars.by_ref() {
                    end = j + c.len_utf8();
                    if escaped {
                        escaped = false;
                        continue;
                    }
                    if c == '\\' {
                        escaped = true;
                        continue;
                    }
                    if c == '"' {
                        break;
                    }
                }
                while let Some(&(_, next)) = chars.peek() {
                    if next.is_whitespace() || next == '(' || next == ')' {
                        break;
                    }
                    if next == '<' {
                        for (j, c) in chars.by_ref() {
                            end = j + c.len_utf8();
                            if c == '>' {
                                break;
                            }
                        }
                    } else if let Some((j, c)) = chars.next() {
                        end = j + c.len_utf8();
                    }
                }
                out.push(SseTok::Atom(sse[idx..end].to_owned()));
            }
            '?' => {
                let start = idx + ch.len_utf8();
                let mut end = start;
                while let Some(&(j, next)) = chars.peek() {
                    if next.is_whitespace() || next == '(' || next == ')' {
                        break;
                    }
                    end = j + next.len_utf8();
                    chars.next();
                }
                if end > start {
                    out.push(SseTok::Var(sse[start..end].to_owned()));
                } else {
                    out.push(SseTok::Atom("?".to_owned()));
                }
            }
            _ => {
                let mut end = idx + ch.len_utf8();
                while let Some(&(j, next)) = chars.peek() {
                    if next.is_whitespace() || next == '(' || next == ')' {
                        break;
                    }
                    end = j + next.len_utf8();
                    chars.next();
                }
                out.push(SseTok::Atom(sse[idx..end].to_owned()));
            }
        }
    }
    out
}

fn skip_sexp(tokens: &[SseTok], pos: usize) -> usize {
    match tokens.get(pos) {
        None => pos,
        Some(SseTok::LParen) => {
            let mut depth = 1usize;
            let mut i = pos + 1;
            while i < tokens.len() && depth > 0 {
                match tokens[i] {
                    SseTok::LParen => depth += 1,
                    SseTok::RParen => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            i
        }
        Some(_) => pos + 1,
    }
}

fn inspect_outer_form(tokens: &[SseTok]) -> (FfiQueryKind, Vec<String>) {
    let mut pos = 0usize;
    loop {
        if tokens.get(pos) != Some(&SseTok::LParen) {
            break;
        }
        match tokens.get(pos + 1) {
            Some(SseTok::Atom(head)) if head == "base" => {
                pos = skip_sexp(tokens, pos + 2);
            }
            Some(SseTok::Atom(head)) if head == "dataset" => {
                pos = skip_sexp(tokens, pos + 2);
            }
            _ => break,
        }
    }

    if tokens.get(pos) != Some(&SseTok::LParen) {
        return (FfiQueryKind::Select, Vec::new());
    }
    match tokens.get(pos + 1) {
        Some(SseTok::Atom(head)) if head == "construct" => {
            return (FfiQueryKind::Construct, Vec::new());
        }
        Some(SseTok::Atom(head)) if head == "describe" => {
            return (FfiQueryKind::Describe, Vec::new());
        }
        Some(SseTok::Atom(head)) if head == "ask" => return (FfiQueryKind::Ask, Vec::new()),
        _ => {}
    }

    loop {
        if tokens.get(pos) != Some(&SseTok::LParen) {
            return (FfiQueryKind::Select, Vec::new());
        }
        match tokens.get(pos + 1) {
            Some(SseTok::Atom(head)) if head == "project" => {
                let mut vars = Vec::new();
                if tokens.get(pos + 2) == Some(&SseTok::LParen) {
                    let mut i = pos + 3;
                    while i < tokens.len() && tokens[i] != SseTok::RParen {
                        if let SseTok::Var(name) = &tokens[i] {
                            vars.push(name.clone());
                        }
                        i += 1;
                    }
                }
                return (FfiQueryKind::Select, vars);
            }
            Some(SseTok::Atom(head)) if head == "distinct" || head == "reduced" => {
                pos += 2;
            }
            Some(SseTok::Atom(head)) if head == "slice" => {
                let after_start = skip_sexp(tokens, pos + 2);
                pos = skip_sexp(tokens, after_start);
            }
            Some(SseTok::Atom(head)) if head == "order" => {
                pos = skip_sexp(tokens, pos + 2);
            }
            _ => return (FfiQueryKind::Select, Vec::new()),
        }
    }
}

fn is_outer_select_star(original: &str) -> bool {
    let mut rest = skip_ws_and_comments(original);
    loop {
        if let Some(after) = strip_keyword(rest, "BASE") {
            let after = skip_ws_and_comments(after);
            rest = skip_ws_and_comments(skip_iri(after));
        } else if let Some(after) = strip_keyword(rest, "PREFIX") {
            let after = skip_ws_and_comments(after);
            let Some(colon) = after.find(':') else {
                return false;
            };
            let after_colon = skip_ws_and_comments(&after[colon + 1..]);
            rest = skip_ws_and_comments(skip_iri(after_colon));
        } else {
            break;
        }
    }
    let Some(after_select) = strip_keyword(rest, "SELECT") else {
        return false;
    };
    let mut after = skip_ws_and_comments(after_select);
    if let Some(a) = strip_keyword(after, "DISTINCT") {
        after = skip_ws_and_comments(a);
    } else if let Some(a) = strip_keyword(after, "REDUCED") {
        after = skip_ws_and_comments(a);
    }
    after.starts_with('*')
}

fn skip_ws_and_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with('#') {
            match s.find('\n') {
                Some(nl) => s = &s[nl + 1..],
                None => return "",
            }
        } else {
            return s;
        }
    }
}

fn skip_iri(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix('<')
        && let Some(end) = rest.find('>')
    {
        return &rest[end + 1..];
    }
    s
}

fn strip_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let head = s.get(..kw.len())?;
    if !head.eq_ignore_ascii_case(kw) {
        return None;
    }
    let rest = &s[kw.len()..];
    if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    Some(rest)
}

fn reorder_select_star(original: &str, vars: &mut [String]) {
    let pos = |v: &str| {
        [format!("?{v}"), format!("${v}")]
            .iter()
            .filter_map(|pat| {
                original
                    .match_indices(pat.as_str())
                    .find(|(i, _)| {
                        !original[i + pat.len()..]
                            .starts_with(|c: char| c.is_alphanumeric() || c == '_')
                    })
                    .map(|(i, _)| i)
            })
            .min()
            .unwrap_or(usize::MAX)
    };
    vars.sort_by_cached_key(|v| pos(v));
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

/// Query execution result paired with native Rust execution and batch-encoding time in
/// nanoseconds, excluding FFI/JVM lifting.
#[derive(Debug, uniffi::Record)]
pub struct TimedExecution {
    pub execution: Execution,
    pub native_nanos: u64,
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
    native_nanos: AtomicU64,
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
            native_nanos: AtomicU64::new(0),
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
            native_nanos: AtomicU64::new(0),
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
        let _timer = NanosGuard::new(&self.native_nanos);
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
        let _timer = NanosGuard::new(&self.native_nanos);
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

    /// Run the query as `execute` does, returning the execution together with its native
    /// Rust elapsed nanoseconds (excluding FFI/JVM lifting).
    pub fn execute_timed(&self, first_rows: u32) -> FfiResult<TimedExecution> {
        let execution = self.execute(first_rows)?;
        let native_nanos = self.native_nanos.swap(0, Ordering::Relaxed);
        Ok(TimedExecution {
            execution,
            native_nanos,
        })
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
        let _timer = NanosGuard::new(&self.native_nanos);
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

    /// Run the query as `execute_with` does, returning the execution together with its
    /// native Rust elapsed nanoseconds (excluding FFI/JVM lifting).
    pub fn execute_with_timed(&self, first_rows: u32, auto: bool) -> FfiResult<TimedExecution> {
        let execution = self.execute_with(first_rows, auto)?;
        let native_nanos = self.native_nanos.swap(0, Ordering::Relaxed);
        Ok(TimedExecution {
            execution,
            native_nanos,
        })
    }

    /// The next batch of up to `max_rows` rows (fewer when the batch reaches 1 MiB). Only
    /// a query that `execute_with` streams can fail here, and its rows then end.
    pub fn next_batch(&self, max_rows: u32) -> FfiResult<Batch> {
        let _timer = NanosGuard::new(&self.native_nanos);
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

    /// Return and reset the native execution time accumulated by this query, in nanoseconds.
    pub fn take_native_nanos(&self) -> u64 {
        self.native_nanos.swap(0, Ordering::Relaxed)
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

/// A reusable pre-parsed SPARQL query handle (P04 item 32).
///
/// Parses and validates the query once and retains the parsed AST. Eager `SELECT`, `ASK`,
/// and unbound `CONSTRUCT`/`DESCRIBE` executions via [`FfiQuery::execute`] skip re-parsing
/// and plan against the target snapshot; scalar-bound `CONSTRUCT`/`DESCRIBE` executions,
/// streaming cursors (`open_cursor`), and automatic execution (`execute_with`) re-parse
/// from the stored text.
#[derive(uniffi::Object)]
pub struct FfiPlan {
    ds: Weak<crate::Inner>,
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
        let sse = parsed.to_sse();
        let meta = inspect_sse(&sse, &text);
        let parameter_set: HashSet<String> = meta.parameters.iter().cloned().collect();
        let executor: ParsedExecutor =
            Arc::new(move |snap, opts| sparkles::sparql::execute_query(snap, &parsed, opts, 0.0));
        Ok(Self {
            ds: Arc::downgrade(&ds),
            text,
            base_opts,
            kind: meta.kind,
            variables: meta.variables,
            parameters: meta.parameters,
            parameter_set,
            executor,
        })
    }

    fn dataset(&self) -> FfiResult<Arc<crate::Inner>> {
        self.ds
            .upgrade()
            .ok_or_else(|| FfiError::new(ErrorKind::Invalid, "the dataset is closed"))
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_on(
        &self,
        ds: &crate::Inner,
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
            ds.term_cache(),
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
        let ds = self.dataset()?;
        self.bind_on(
            &ds,
            ds.ds.snapshot(),
            ds.labels(),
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
        let ds = self.dataset()?;
        if !Arc::ptr_eq(&ds, &txn.ds) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "read transaction belongs to a different dataset",
            ));
        }
        self.bind_on(
            &ds,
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
        let ds = self.dataset()?;
        if !Arc::ptr_eq(&ds, &txn.ds) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "write transaction belongs to a different dataset",
            ));
        }
        let snap = txn.view()?;
        self.bind_on(
            &ds,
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
