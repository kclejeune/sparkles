//! Compiling a query against a snapshot and running it as a resumable cursor.
//!
//! One account covers a request from its text to its last row: the parser, the compiler,
//! the query, the reads that complete its rows and the rows themselves charge one memory
//! limit and stop at one deadline.

use crate::ast;
use crate::compile::{Config, Plan, compile};
use crate::error::{Code, CypherError, Diagnostic, Notification, Pos, Result};
use crate::meter::Meter;
use crate::names::{FactsCache, Names, Role};
use crate::parser;
use crate::read::Reader;
use crate::row::{Batch, element_id};
use crate::settings::{MultiValued, Settings};
use crate::shape::{self, Shown};
use crate::value::Parameters;
use oxrdf::{Literal, NamedNode, Term, Variable};
use sparkles_core::sparql::evidence::Reading;
use sparkles_core::sparql::output::{OutputBudget, OwnedRow};
use sparkles_core::sparql::reasoning::Applied;
use sparkles_core::sparql::{
    AggregateErrors, CursorStats, PlanInfo, QueryCursor, QueryOptions, depth, explain_query,
};
use sparkles_core::store::Snapshot;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Stack for the levels of the parser's and the compiler's recursion, in plan levels.
const STACK: usize = 1024;

/// The most rows of one batch, whose nodes and relationships are completed together.
pub const PAGE: usize = 4096;

/// What a request asks besides its text, on top of the dataset's settings.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// how the engine runs the query: the caller's view, budgets and reasoning
    pub query: QueryOptions,
    pub languages: Option<Vec<String>>,
    pub multi_valued: Option<MultiValued>,
    pub namespace: Option<String>,
    /// refuse a query whose answer could differ from openCypher's
    pub strict: bool,
    /// the dataset's prefixes
    pub prefixes: Vec<(String, String)>,
    /// the greatest upper bound of a variable-length pattern, which the dataset's
    /// setting can only lower
    pub max_path_length: Option<u32>,
}

/// A compiled query with everything it needs to run on one snapshot.
pub struct Prepared {
    pub(crate) reader: Reader,
    pub(crate) names: Names,
    languages: Vec<String>,
    multi_valued: MultiValued,
    pub(crate) plan: Plan,
    /// what the query's first word asks for
    pub mode: ast::Mode,
    pub compile_ms: f64,
}

/// Parse and compile a query against a snapshot.
pub fn prepare<'p>(
    snap: Arc<Snapshot>,
    facts: &FactsCache,
    settings: Arc<Settings>,
    text: &str,
    parameters: impl Into<Parameters<'p>>,
    options: &Options,
) -> Result<Prepared> {
    let started = Instant::now();
    let mut query = options.query.clone();
    // one deadline, one count of rows and one reading of aggregates for every query of
    // the request
    if let Some(end) = query.timeout.take().and_then(|t| started.checked_add(t)) {
        query.deadline = Some(query.deadline.map_or(end, |d| d.min(end)));
    }
    query.work.get_or_insert_with(Default::default);
    query.aggregate_errors = Some(AggregateErrors::Sparkles);
    query.list_bindings.clear();
    query.initial_bindings.clear();
    // terms are matched as written, not resolved against the prefixes of the request
    query.prefixes.clear();
    let reader = Reader::new(snap, query)?;
    // the syntax tree lives until the query is compiled
    let mut tree = Meter::new(&reader.budget)?;
    let ast = depth::with_stack(STACK, || parser::parse(text, &mut tree))?;
    let facts = facts.get(&reader)?;
    let config = Config {
        languages: options
            .languages
            .clone()
            .unwrap_or_else(|| settings.languages.clone()),
        multi_valued: if options.strict {
            MultiValued::Error
        } else {
            options
                .multi_valued
                .or(settings.multi_valued)
                .unwrap_or_default()
        },
        strict: options.strict,
        max_path_length: {
            let ceiling = options
                .max_path_length
                .unwrap_or(crate::settings::DEFAULT_MAX_PATH_LENGTH);
            settings.max_path_length.map_or(ceiling, |n| n.min(ceiling))
        },
    };
    let names = Names::new(
        facts,
        settings,
        options.namespace.clone(),
        options
            .prefixes
            .iter()
            .chain(&ast.prefixes)
            .cloned()
            .collect::<Vec<_>>(),
    );
    let held = Meter::new(&reader.budget)?;
    let plan = depth::with_stack(STACK, || {
        compile(&ast, &names, parameters.into(), &config, &reader, held)
    })?;
    reader.budget.check()?;
    Ok(Prepared {
        reader,
        names,
        languages: config.languages,
        multi_valued: config.multi_valued,
        plan,
        mode: ast.mode,
        compile_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}

/// What [`Prepared::explain`] returns, in the order its members are written.
#[derive(serde::Serialize)]
pub struct Explained {
    pub sparql: String,
    pub algebra: String,
    pub plan: PlanInfo,
    pub notifications: Vec<Notification>,
    /// pays for the texts
    #[serde(skip)]
    _held: Meter,
}

impl Explained {
    /// The request's account, for the body that a caller writes.
    pub fn budget(&self) -> &OutputBudget {
        self._held.budget()
    }
}

/// A text that the request's account admits as it grows.
struct Text<'m> {
    text: String,
    held: &'m mut Meter,
    failure: Option<CypherError>,
}

impl std::fmt::Write for Text<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let end = self.text.len() + s.len();
        if end > self.text.capacity() {
            let to = end.max(self.text.capacity().saturating_mul(2)).max(256);
            if let Err(e) = self.held.add(to as u64) {
                self.failure = Some(e);
                return Err(std::fmt::Error);
            }
            self.text.reserve_exact(to - self.text.len());
        }
        self.text.push_str(s);
        Ok(())
    }
}

impl Prepared {
    /// The query as SPARQL text.
    pub fn sparql(&self) -> String {
        depth::with_stack(STACK, || self.plan.query.to_string())
    }

    /// The query as an SSE algebra expression.
    pub fn algebra(&self) -> String {
        depth::with_stack(STACK, || self.plan.query.to_sse())
    }

    /// Both texts of the query within the request's memory limit.
    pub(crate) fn texts(&self, held: &mut Meter) -> Result<(String, String)> {
        let mut out = Text {
            text: String::new(),
            held: &mut *held,
            failure: None,
        };
        let done = depth::with_stack(STACK, || write!(out, "{}", self.plan.query));
        let Text { text, failure, .. } = out;
        if done.is_err() {
            return Err(failure.unwrap_or_else(|| {
                sparkles_core::Error::Invalid("the query has no text".into()).into()
            }));
        }
        // the algebra has the same terms with other words around them
        held.many(2, text.len() + 1024)?;
        Ok((text, self.algebra()))
    }

    pub fn fields(&self) -> &[String] {
        &self.plan.fields
    }

    pub fn notifications(&self) -> &[Notification] {
        &self.plan.notifications
    }

    /// Plan the query without running it.
    pub fn explain(self) -> Result<Explained> {
        let mut held = Meter::new(&self.reader.budget)?;
        let (sparql, algebra) = self.texts(&mut held)?;
        // the planner copies the algebra, rewrites it and writes it once more
        held.many(4, algebra.len())?;
        drop(algebra);
        let mut o = self.reader.options.clone();
        o.initial_bindings = self.plan.seeds.clone();
        let (algebra, plan) = explain_query(
            self.reader.snap.clone(),
            &self.plan.query,
            &o,
            Some(&self.reader.budget),
        )?;
        Ok(Explained {
            sparql,
            algebra,
            plan,
            notifications: self.plan.notifications,
            _held: held,
        })
    }

    /// Open the query as a cursor of typed rows. Each batch completes its own nodes and
    /// relationships, so the first rows do not wait for the last.
    pub fn open(self) -> Result<Cursor> {
        Cursor::new(self, true)
    }

    /// Like [`Prepared::open`] for a consumer that writes RDF terms. A returned node or
    /// relationship comes without its labels and properties, and a returned list or path
    /// as its `spk:list` literal, which saves the reads that a term does not show.
    pub fn open_terms(self) -> Result<Cursor> {
        Cursor::new(self, false)
    }

    /// Run the query to its end and keep every row. With `whole`, returned nodes and
    /// relationships are read with their labels and properties, which only the JSON
    /// format shows.
    pub fn run(self, whole: bool) -> Result<Answer> {
        let mut cursor = Cursor::new(self, whole)?;
        let mut batches = Vec::new();
        while let Some(b) = cursor.next_batch(PAGE)? {
            batches.push(b);
        }
        Ok(Answer { batches, cursor })
    }

    /// Report a property with several values where the query needs one.
    pub(crate) fn several(
        &self,
        notes: &mut Vec<Notification>,
        key: &NamedNode,
        text: &str,
        pos: Pos,
        node: Option<&Term>,
    ) -> Result<()> {
        let name = self.names.show(Role::Key, key);
        if self.multi_valued == MultiValued::Error {
            let id = node.map_or_else(|| "a node".to_string(), element_id);
            return Err(Diagnostic::new(
                Code::MultiValued,
                "MultiValuedProperty",
                format!("{text} has several values for {id}, and one is needed"),
            )
            .at(pos)
            .with("node", id)
            .with("property", key.as_str())
            .into());
        }
        let n = Notification {
            code: "multi-valued-property",
            severity: "INFORMATION",
            message: format!("{name} has several values for some nodes. {text} returns the least."),
            position: Some(pos),
            role: None,
        };
        if !notes
            .iter()
            .any(|m| m.code == n.code && m.message == n.message)
        {
            notes.push(n);
        }
        Ok(())
    }

    /// The values that count under the language preference.
    pub(crate) fn preferred<'v>(
        &self,
        values: &'v [Arc<Literal>],
    ) -> impl Iterator<Item = &'v Arc<Literal>> + use<'v> {
        let fits = |l: &Literal, want: &str| l.language().is_some_and(|t| in_range(t, want));
        let range = self
            .languages
            .iter()
            .find(|want| values.iter().any(|l| fits(l, want)))
            .cloned();
        values
            .iter()
            .filter(move |l| range.as_deref().is_none_or(|want| fits(l, want)))
    }
}

/// Basic filtering of RFC 4647, as `LANGMATCHES` does it.
fn in_range(tag: &str, range: &str) -> bool {
    tag.eq_ignore_ascii_case(range)
        || tag
            .get(..range.len())
            .is_some_and(|t| t.eq_ignore_ascii_case(range))
            && tag.as_bytes().get(range.len()) == Some(&b'-')
}

/// A running query whose rows come in batches, on demand (spec F01 §6.3 and F29 §10).
///
/// A pull goes on where the last one ended, after any pause. The cursor keeps the
/// snapshot, the graph view, the memory account and the absolute deadline of its request,
/// and the deadline also counts the time between two pulls. [`Cursor::close`] discards the
/// rows that are left. After an error the cursor has no more rows.
pub struct Cursor {
    inner: QueryCursor,
    /// the column of each variable
    columns: HashMap<Variable, usize>,
    /// a row read to learn whether there is one more
    ahead: Option<OwnedRow>,
    reads: Vec<(NamedNode, Pos, String)>,
    notifications: Vec<Notification>,
    shown: Shown,
    whole: bool,
    failed: bool,
    rows: usize,
    exec: Duration,
    prepared: Prepared,
}

impl Cursor {
    fn new(prepared: Prepared, whole: bool) -> Result<Cursor> {
        let started = Instant::now();
        let plan = &prepared.plan;
        let reader = &prepared.reader;
        let mut notifications = plan.notifications.clone();
        for c in &plan.checks {
            let mut node: Option<Option<Term>> = None;
            reader.each(&c.query, plan.seeds.clone(), &mut |row| {
                node.get_or_insert_with(|| row.first().cloned().flatten());
                Ok(())
            })?;
            if let Some(node) = node {
                prepared.several(&mut notifications, &c.key, &c.text, c.pos, node.as_ref())?;
            }
        }
        let inner = reader.answer(&plan.query, &plan.seeds, prepared.compile_ms)?;
        let columns = inner
            .variables()
            .iter()
            .enumerate()
            .map(|(i, v)| (Variable::new_unchecked(v.as_str()), i))
            .collect();
        Ok(Cursor {
            inner,
            columns,
            ahead: None,
            reads: shape::late_reads(plan),
            notifications,
            shown: Shown::new(Meter::new(&reader.budget)?),
            whole,
            failed: false,
            rows: 0,
            exec: started.elapsed(),
            prepared,
        })
    }

    /// The names of the columns.
    pub fn fields(&self) -> &[String] {
        self.prepared.fields()
    }

    pub fn prepared(&self) -> &Prepared {
        &self.prepared
    }

    /// The notifications so far. A batch can add one, so the list is complete after the
    /// last row.
    pub fn notifications(&self) -> &[Notification] {
        &self.notifications
    }

    /// The next rows, at most `rows` of them and at most [`PAGE`], or `None` after the
    /// last. A batch is shorter than that only at the end.
    pub fn next_batch(&mut self, rows: usize) -> Result<Option<Batch>> {
        self.timed(|c| c.pull(rows.clamp(1, PAGE)))
    }

    /// Whether a row is left. This can read one row ahead, which the next batch returns.
    pub fn has_more(&mut self) -> Result<bool> {
        self.timed(|c| {
            if c.ahead.is_some() {
                // the row is here, and the request may have ended since
                c.budget().check()?;
            } else {
                c.ahead = c.lines(1)?.pop();
            }
            Ok(c.ahead.is_some())
        })
    }

    fn timed<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.failed {
            return Err(sparkles_core::Error::Invalid(
                "the query failed, and its cursor has no more rows".into(),
            )
            .into());
        }
        let started = Instant::now();
        let out = f(self);
        self.exec += started.elapsed();
        if out.is_err() {
            self.failed = true;
            self.close();
        }
        out
    }

    /// Read rows of the query, fewer than asked only at its end.
    fn lines(&mut self, rows: usize) -> Result<Vec<OwnedRow>> {
        let mut lines: Vec<OwnedRow> = self.ahead.take().into_iter().collect();
        while lines.len() < rows {
            let Some(batch) = self.inner.next_batch_at_most(rows - lines.len())? else {
                break;
            };
            for i in 0..batch.len() {
                lines.push(batch.row(i)?);
            }
            // the row limit counts the answer, however it is divided
            self.budget().check_rows(self.rows + lines.len())?;
        }
        Ok(lines)
    }

    fn pull(&mut self, rows: usize) -> Result<Option<Batch>> {
        let mut held = Meter::new(self.budget())?;
        held.many(rows, 2 * size_of::<OwnedRow>())?;
        let lines = self.lines(rows)?;
        if lines.is_empty() {
            return Ok(None);
        }
        let count = lines.len();
        let (rows, held) = shape::complete(
            &self.prepared,
            &self.columns,
            &self.reads,
            lines,
            self.whole,
            &mut self.shown,
            &mut self.notifications,
        )?;
        self.rows += count;
        Ok(Some(Batch { rows, _held: held }))
    }

    /// Stop the query and discard the rows that are left.
    pub fn close(&mut self) {
        self.ahead = None;
        self.inner.close();
    }

    /// Close the cursor and take the plan with the counts of the run, once.
    pub fn finish_plan(&mut self) -> Result<PlanInfo> {
        self.ahead = None;
        Ok(self.inner.finish_plan()?)
    }

    /// The query as SPARQL text and as an algebra expression, within the request's
    /// memory limit.
    pub fn texts(&self) -> Result<(String, String)> {
        self.prepared.texts(&mut Meter::new(self.budget())?)
    }

    /// What the query did so far. The rows are those of the batches, and the peak of
    /// memory is that of the whole request.
    pub fn stats(&self) -> CursorStats {
        let mut stats = self.inner.stats();
        stats.emitted_rows = self.rows as u64;
        stats.mem_peak_bytes = self.budget().peak_bytes();
        stats
    }

    /// The time spent on opening the cursor and on its pulls.
    pub fn exec_ms(&self) -> f64 {
        self.exec.as_secs_f64() * 1000.0
    }

    /// The request's account, for what a consumer keeps beside the batches.
    pub fn budget(&self) -> &OutputBudget {
        &self.prepared.reader.budget
    }

    /// What query-time reasoning derived for the query.
    pub fn reasoning(&self) -> Option<Arc<Applied>> {
        self.inner.reasoning()
    }

    /// What the caller of this query sees of the materialized inferences.
    #[doc(hidden)]
    pub fn reading(&self) -> Reading<'_> {
        self.inner.reading()
    }
}

/// The whole answer of a query, for a caller that wants every row at once.
pub struct Answer {
    pub(crate) batches: Vec<Batch>,
    pub(crate) cursor: Cursor,
}

impl Answer {
    pub fn fields(&self) -> &[String] {
        self.cursor.fields()
    }

    pub fn batches(&self) -> &[Batch] {
        &self.batches
    }

    /// The rows in order.
    pub fn rows(&self) -> impl Iterator<Item = &[crate::row::Value]> {
        self.batches
            .iter()
            .flat_map(|b| b.rows().iter().map(Vec::as_slice))
    }

    pub fn notifications(&self) -> &[Notification] {
        self.cursor.notifications()
    }

    pub fn stats(&self) -> CursorStats {
        self.cursor.stats()
    }

    pub fn exec_ms(&self) -> f64 {
        self.cursor.exec_ms()
    }

    pub fn len(&self) -> usize {
        self.cursor.rows
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_limits_parser_and_expression_depth() {
        let parse = |text: &str| {
            depth::with_stack(STACK, || {
                parser::parse(text, &mut crate::meter::unlimited()).map(drop)
            })
        };
        // Parentheses grow parser recursion, additions grow only the expression tree.
        let parens = |n: usize| format!("RETURN {}1{}", "(".repeat(n), ")".repeat(n));
        let sum = |n: usize| format!("RETURN 1{}", " + 1".repeat(n));
        let max = parser::MAX_NESTING as usize;
        parse(&parens(max - 1)).unwrap();
        parse(&sum(max - 1)).unwrap();
        for (query, detail) in [
            (parens(max), "NestingTooDeep"),
            (sum(max), "NestingTooDeep"),
            ("RETURN (1".into(), "UnexpectedSyntax"),
        ] {
            let err = parse(&query).unwrap_err();
            let CypherError::Query(d) = err else {
                panic!("{err}")
            };
            assert_eq!(d.code, Code::Syntax);
            assert_eq!(d.detail, detail);
            let pos = d.pos.unwrap();
            assert_eq!(pos.line, 1);
            assert!((1..=query.len() + 1).contains(&(pos.column as usize)));
        }
    }

    #[test]
    fn a_language_range_matches_whole_subtags() {
        assert!(in_range("de-AT", "de"));
        assert!(in_range("DE", "de"));
        assert!(!in_range("den", "de"));
        assert!(!in_range("en", "de"));
    }
}
