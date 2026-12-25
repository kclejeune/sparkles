//! Running a compiled query, and the reads that complete its rows (spec F01 §6.3): the
//! labels and properties of returned nodes, the properties of returned relationships, and
//! the properties that only the final `RETURN` names. They go through the snapshot, graph
//! view and budgets of the query itself.

use crate::compile::{Config, Entry, Plan, Shape, compile, select};
use crate::error::{Code, CypherError, Diagnostic, Notification, Pos, Result};
use crate::names::{FactsCache, Names, RDF_REIFIES, Role};
use crate::settings::{MultiValued, Settings};
use crate::value::Const;
use crate::{ast, compile::alg, parser};
use oxrdf::vocab::{rdf, rdfs};
use oxrdf::{NamedNode, Term, Variable};
use serde_json::{Map, Value as J};
use spargebra::algebra::{GraphPattern, OrderExpression};
use spargebra::term::GroundTerm;
use sparkles_core::sparql::cypher::list_items;
use sparkles_core::sparql::output::{OutputReservation, OwnedTerm};
use sparkles_core::sparql::{
    AggregateErrors, PlanInfo, QueryOptions, QueryResult, depth, execute_query, explain_query,
};
use sparkles_core::store::Snapshot;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

/// Stack for the levels of the parser's and the compiler's recursion, in plan levels.
const STACK: usize = 1024;

/// How many subjects one lookup reads.
const BATCH: usize = 4096;

/// How many blank nodes one lookup reads. Each needs a branch of a `UNION`.
const BLANKS: usize = 128;

/// How many rows are decoded at a time.
pub(crate) const PAGE: usize = 1024;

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
    snap: Arc<Snapshot>,
    options: QueryOptions,
    names: Names,
    languages: Vec<String>,
    multi_valued: MultiValued,
    plan: Plan,
    /// what the query's first word asks for
    pub mode: ast::Mode,
    pub compile_ms: f64,
}

/// Parse and compile a query against a snapshot.
pub fn prepare(
    snap: Arc<Snapshot>,
    facts: &FactsCache,
    settings: Arc<Settings>,
    text: &str,
    parameters: &Map<String, J>,
    options: &Options,
) -> Result<Prepared> {
    let started = Instant::now();
    let mut query = options.query.clone();
    // one deadline, one count of rows and one reading of aggregates for every query of
    // the request
    if let Some(t) = query.timeout.take() {
        let end = started + t;
        query.deadline = Some(query.deadline.map_or(end, |d| d.min(end)));
    }
    query.work.get_or_insert_with(Default::default);
    query.aggregate_errors = Some(AggregateErrors::Sparkles);
    query.list_bindings.clear();
    query.initial_bindings.clear();
    // terms are matched as written, not resolved against the prefixes of the request
    query.prefixes.clear();
    let ast = depth::with_stack(STACK, || parser::parse(text))?;
    let facts = facts.get(&snap, &query)?;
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
    let plan = depth::with_stack(STACK, || compile(&ast, &names, parameters, &config))?;
    Ok(Prepared {
        snap,
        options: query,
        names,
        languages: config.languages,
        multi_valued: config.multi_valued,
        plan,
        mode: ast.mode,
        compile_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}

/// The properties of a subject in the order of their names, each with its values in
/// SPARQL's order, and a node's labels.
#[derive(Default)]
pub(crate) struct Entity {
    pub labels: Vec<String>,
    pub props: Vec<(String, Vec<OwnedTerm>)>,
}

#[allow(
    clippy::mutable_key_type,
    reason = "OwnedTerm hashes and compares its immutable term, not its owner"
)]
type ByTerm<T> = HashMap<OwnedTerm, T>;

/// The answer of a query. Its rows are shaped as they are written.
pub struct Answer {
    pub(crate) prepared: Prepared,
    pub(crate) result: QueryResult,
    /// the column of each variable
    pub(crate) columns: HashMap<Variable, usize>,
    pub(crate) entities: ByTerm<Entity>,
    pub(crate) late: HashMap<NamedNode, ByTerm<Vec<OwnedTerm>>>,
    notifications: Vec<Notification>,
    pub exec_ms: f64,
    // after the maps whose storage it admits
    _held: OutputReservation,
}

/// What [`Prepared::explain`] returns, in the order its members are written.
#[derive(serde::Serialize)]
pub struct Explained {
    pub sparql: String,
    pub algebra: String,
    pub plan: PlanInfo,
    pub notifications: Vec<Notification>,
}

/// The subjects whose properties a result needs.
#[derive(Default)]
#[allow(clippy::mutable_key_type)]
struct Wanted {
    entities: HashSet<OwnedTerm>,
    late: HashMap<NamedNode, HashSet<OwnedTerm>>,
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

    pub fn fields(&self) -> &[String] {
        &self.plan.fields
    }

    pub fn notifications(&self) -> &[Notification] {
        &self.plan.notifications
    }

    /// Plan the query without running it.
    pub fn explain(self) -> Result<Explained> {
        let mut o = self.options.clone();
        o.initial_bindings = self.plan.seeds.clone();
        let (algebra, plan) = explain_query(self.snap.clone(), &self.plan.query, &o)?;
        Ok(Explained {
            sparql: self.sparql(),
            algebra,
            plan,
            notifications: self.plan.notifications,
        })
    }

    fn execute(&self, query: &spargebra::Query, seeds: Vec<(String, Term)>) -> Result<QueryResult> {
        let mut o = self.options.clone();
        o.initial_bindings = seeds;
        // a lookup is not the answer, whose rows alone the row budget counts
        o.max_rows = None;
        o.no_plan_patterns = true;
        Ok(execute_query(self.snap.clone(), query, &o, 0.0)?)
    }

    /// Run the query and read what its rows need. With `whole`, returned nodes and
    /// relationships are read with their labels and properties, which only the JSON
    /// format shows.
    pub fn run(self, whole: bool) -> Result<Answer> {
        let started = Instant::now();
        let mut o = self.options.clone();
        o.initial_bindings = self.plan.seeds.clone();
        let result = execute_query(self.snap.clone(), &self.plan.query, &o, self.compile_ms)?;
        let mut notifications = self.plan.notifications.clone();
        for c in &self.plan.checks {
            let r = self.execute(&c.query, self.plan.seeds.clone())?;
            if r.table().is_empty() {
                continue;
            }
            let rows = r.rows_range(0..1)?;
            let node = rows
                .iter()
                .next()
                .and_then(|r| r.values().first().cloned().flatten());
            self.several(&mut notifications, &c.key, &c.text, c.pos, node.as_ref())?;
        }
        let columns: HashMap<Variable, usize> = result
            .variables()
            .iter()
            .enumerate()
            .map(|(i, v)| (Variable::new_unchecked(v.as_str()), i))
            .collect();
        let held = result.output_budget().reserve(0)?;
        let mut answer = Answer {
            prepared: self,
            result,
            columns,
            entities: ByTerm::default(),
            late: HashMap::new(),
            notifications,
            exec_ms: 0.0,
            _held: held,
        };
        answer.complete(whole)?;
        answer.exec_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(answer)
    }

    /// Report a property with several values where the query needs one.
    fn several(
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
    fn preferred<'v>(&self, values: &'v [OwnedTerm]) -> Vec<&'v OwnedTerm> {
        for want in &self.languages {
            let hit: Vec<&OwnedTerm> = values
                .iter()
                .filter(|v| {
                    matches!(v.as_term(), Term::Literal(l)
                        if l.language().is_some_and(|t| in_range(t, want)))
                })
                .collect();
            if !hit.is_empty() {
                return hit;
            }
        }
        values.iter().collect()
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

/// The identifier of a node or relationship (spec F01 §5.4).
pub(crate) fn element_id(t: &Term) -> String {
    match t {
        Term::NamedNode(n) => n.as_str().to_string(),
        t => t.to_string(),
    }
}

/// The parts of a relationship's identity term: its reifier, start, type and end.
pub(crate) fn relationship(t: &Term) -> Option<(Option<Term>, Term, &NamedNode, &Term)> {
    let Term::Triple(t) = t else { return None };
    if t.predicate.as_str() != RDF_REIFIES {
        return Some((None, t.subject.clone().into(), &t.predicate, &t.object));
    }
    let Term::Triple(inner) = &t.object else {
        return None;
    };
    Some((
        Some(t.subject.clone().into()),
        inner.subject.clone().into(),
        &inner.predicate,
        &inner.object,
    ))
}

impl Answer {
    pub fn fields(&self) -> &[String] {
        &self.prepared.plan.fields
    }

    pub fn notifications(&self) -> &[Notification] {
        &self.notifications
    }

    pub fn result(&self) -> &QueryResult {
        &self.result
    }

    pub fn prepared(&self) -> &Prepared {
        &self.prepared
    }

    pub fn len(&self) -> usize {
        self.result.table().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The shapes of a row, by the part of the `UNION` it comes from.
    pub(crate) fn shapes(&self, row: &[Option<Term>]) -> &[Shape] {
        let plan = &self.prepared.plan;
        let part = plan
            .part
            .as_ref()
            .and_then(|v| self.cell(row, v))
            .and_then(|t| match t {
                Term::Literal(l) => l.value().parse::<usize>().ok(),
                _ => None,
            })
            .unwrap_or(0);
        plan.shapes.get(part).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn cell<'r>(&self, row: &'r [Option<Term>], v: &Variable) -> Option<&'r Term> {
        self.columns
            .get(v)
            .and_then(|i| row.get(*i))
            .and_then(Option::as_ref)
    }

    /// Read the labels and properties that the rows need.
    #[allow(clippy::mutable_key_type)]
    fn complete(&mut self, whole: bool) -> Result<()> {
        let mut wanted = Wanted::default();
        let count = self.len();
        let budget = self.result.output_budget();
        let mut start = 0;
        while start < count {
            let end = (start + PAGE).min(count);
            let rows = self.result.rows_range(start..end)?;
            for row in rows.iter() {
                let row = row.values();
                for s in self.shapes(row) {
                    self.want(s, row, whole, &budget, &mut wanted)?;
                }
            }
            // a set entry is a handle, its hash and its share of the table
            let entries =
                wanted.entities.len() + wanted.late.values().map(HashSet::len).sum::<usize>();
            self._held.grow_to(entries as u64 * 48)?;
            start = end;
        }
        for (key, subjects) in wanted.late {
            let mut found: ByTerm<Vec<OwnedTerm>> = ByTerm::default();
            let subjects: Vec<OwnedTerm> = subjects.into_iter().collect();
            self.lookup(&subjects, Some(&key), |s, _, v, _| {
                found.entry(s).or_default().push(v);
                Ok(())
            })?;
            self.late.insert(key, found);
        }
        let subjects: Vec<OwnedTerm> = wanted.entities.into_iter().collect();
        let mut entities: ByTerm<Entity> = ByTerm::default();
        let names = &self.prepared.names;
        // an IRI is written with one name however often it occurs
        let mut shown: HashMap<(bool, NamedNode), String> = HashMap::new();
        self.lookup(&subjects, None, |s, p, v, kind| {
            let e = entities.entry(s).or_default();
            if kind {
                if let Term::NamedNode(c) = v.as_term()
                    && c.as_ref() != rdfs::RESOURCE
                {
                    let name = shown
                        .entry((true, c.clone()))
                        .or_insert_with(|| names.show(Role::Label, c));
                    e.labels.push(name.clone());
                }
                return Ok(());
            }
            let name = shown
                .entry((false, p.clone()))
                .or_insert_with(|| names.show(Role::Key, p));
            match e.props.iter_mut().find(|(n, _)| n == name) {
                Some((_, values)) => values.push(v),
                None => e.props.push((name.clone(), vec![v])),
            }
            Ok(())
        })?;
        for e in entities.values_mut() {
            e.labels.sort_unstable();
            e.props.sort_by(|a, b| a.0.cmp(&b.0));
        }
        self.entities = entities;
        self.report_late()
    }

    /// Notify of, or refuse, the late properties with several values.
    fn report_late(&mut self) -> Result<()> {
        fn walk<'s>(s: &'s Shape, out: &mut Vec<(&'s NamedNode, Pos, &'s str)>) {
            match s {
                Shape::Late { key, pos, text, .. } => out.push((key, *pos, text.as_str())),
                Shape::List(l) => l.iter().for_each(|s| walk(s, out)),
                Shape::Split(a, b) => {
                    walk(a, out);
                    walk(b, out);
                }
                Shape::Map(_, m) => m.iter().for_each(|e| {
                    if let Entry::Key(_, s) = e {
                        walk(s, out);
                    }
                }),
                _ => {}
            }
        }
        let mut reads = Vec::new();
        for s in self.prepared.plan.shapes.iter().flatten() {
            walk(s, &mut reads);
        }
        let mut notes = std::mem::take(&mut self.notifications);
        for (key, pos, text) in reads {
            let Some(found) = self.late.get(key) else {
                continue;
            };
            // the node of the message does not depend on the order of the table
            let several = found
                .iter()
                .filter(|(_, v)| self.prepared.preferred(v).len() > 1)
                .map(|(s, _)| s.as_term())
                .min_by_key(|t| t.to_string());
            if let Some(node) = several {
                self.prepared
                    .several(&mut notes, key, text, pos, Some(node))?;
            }
        }
        self.notifications = notes;
        Ok(())
    }

    #[allow(clippy::mutable_key_type)]
    fn want(
        &self,
        s: &Shape,
        row: &[Option<Term>],
        whole: bool,
        budget: &sparkles_core::sparql::output::OutputBudget,
        out: &mut Wanted,
    ) -> Result<()> {
        let entity = |t: &Term, out: &mut Wanted| -> Result<()> {
            if !out.entities.contains(t) {
                out.entities.insert(budget.copy_term(t.as_ref())?);
            }
            Ok(())
        };
        match s {
            Shape::Const(_) | Shape::Row(..) => {}
            Shape::Cell(v) if whole => {
                if let Some(t) = self.cell(row, v) {
                    want_term(t, &mut |t: &Term| entity(t, out))?;
                }
            }
            Shape::Cell(_) => {}
            Shape::Late { subject, key, .. } => {
                if let Some(t) = self.cell(row, subject) {
                    let set = out.late.entry(key.clone()).or_default();
                    if !set.contains(t) {
                        set.insert(budget.copy_term(t.as_ref())?);
                    }
                }
            }
            Shape::Properties { subject, .. } | Shape::Keys { subject, .. } => {
                if let Some(t) = self.cell(row, subject) {
                    entity(t, out)?;
                }
            }
            Shape::Labels(v) => {
                if let Some(t) = self.cell(row, v) {
                    entity(t, out)?;
                }
            }
            Shape::Split(a, b) => {
                self.want(a, row, false, budget, out)?;
                self.want(b, row, false, budget, out)?;
            }
            Shape::List(l) => {
                for s in l {
                    self.want(s, row, whole, budget, out)?;
                }
            }
            Shape::Map(_, m) => {
                for e in m {
                    match e {
                        // a map is JSON in every format
                        Entry::Key(_, s) => self.want(s, row, true, budget, out)?,
                        Entry::All(v) => {
                            if let Some(t) = self.cell(row, v) {
                                entity(t, out)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Read the literal values of `key`, or every property and class, of the subjects.
    /// `f` receives the subject, the predicate, the value and whether it is a class. The
    /// values of one subject and predicate arrive in SPARQL's order.
    fn lookup(
        &self,
        subjects: &[OwnedTerm],
        key: Option<&NamedNode>,
        mut f: impl FnMut(OwnedTerm, &NamedNode, OwnedTerm, bool) -> Result<()>,
    ) -> Result<()> {
        let (blank, named): (Vec<&OwnedTerm>, Vec<&OwnedTerm>) = subjects
            .iter()
            .partition(|t| matches!(t.as_term(), Term::BlankNode(_)));
        for (batch, blanks) in named
            .chunks(BATCH)
            .map(|b| (b, false))
            .chain(blank.chunks(BLANKS).map(|b| (b, true)))
        {
            let var = |n: &str| Variable::new_unchecked(n);
            let (s, p, v) = (var("s"), var("p"), var("v"));
            let mut seeds = Vec::new();
            let subjects = if blanks {
                let mut out: Option<GraphPattern> = None;
                for (i, t) in batch.iter().enumerate() {
                    let seed = var(&format!("b{i}"));
                    seeds.push((seed.as_str().to_string(), t.as_term().clone()));
                    let one = alg::extend(GraphPattern::default(), &s, alg::var(&seed));
                    out = Some(match out.take() {
                        None => one,
                        Some(o) => alg::union(o, one),
                    });
                }
                out.unwrap_or_default()
            } else {
                let rows = batch
                    .iter()
                    .filter_map(|t| match t.as_term() {
                        Term::NamedNode(n) => Some(vec![Some(GroundTerm::NamedNode(n.clone()))]),
                        _ => None,
                    })
                    .collect();
                alg::values(vec![s.clone()], rows)
            };
            let (read, columns, test) = match key {
                Some(k) => (
                    alg::tp(s.clone(), k.clone(), v.clone()),
                    vec![s.clone(), v.clone()],
                    alg::literal_check(&v),
                ),
                None => (
                    alg::tp(s.clone(), p.clone(), v.clone()),
                    vec![s.clone(), v.clone(), p.clone()],
                    alg::or(
                        alg::literal_check(&v),
                        alg::same(alg::var(&p), alg::iri(&rdf::TYPE.into_owned())),
                    ),
                ),
            };
            let pattern = alg::filter(alg::join(subjects, alg::bgp(vec![read])), Some(test));
            let query = select(alg::project(
                GraphPattern::OrderBy {
                    inner: Box::new(pattern),
                    expression: vec![OrderExpression::Asc(alg::var(&v))],
                },
                columns,
            ));
            let r = self.prepared.execute(&query, seeds)?;
            let table = r.table();
            for i in 0..table.len() {
                if i.is_multiple_of(PAGE) {
                    r.output_budget().check()?;
                }
                let (Some(subject), Some(value)) =
                    (r.term(table.get(i, 0)?)?, r.term(table.get(i, 1)?)?)
                else {
                    continue;
                };
                match key {
                    Some(k) => f(subject, k, value, false)?,
                    None => {
                        let Some(p) = r.term(table.get(i, 2)?)? else {
                            continue;
                        };
                        let Term::NamedNode(p) = p.as_term() else {
                            continue;
                        };
                        let class = p.as_ref() == rdf::TYPE;
                        // a literal object of `rdf:type` is neither a label nor a value
                        f(subject, p, value, class)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// The value of a late property: the least of the values that count.
    pub(crate) fn late_value(&self, key: &NamedNode, subject: &Term) -> Option<&Term> {
        let values = self.late.get(key)?.get(subject)?;
        self.prepared.preferred(values).first().map(|t| t.as_term())
    }

    pub(crate) fn names(&self) -> &Names {
        &self.prepared.names
    }
}

/// The subjects of the properties of a value: a node itself, a relationship's
/// reifier, and those of a list's elements.
fn want_term(t: &Term, f: &mut dyn FnMut(&Term) -> Result<()>) -> Result<()> {
    match t {
        Term::NamedNode(_) | Term::BlankNode(_) => f(t),
        Term::Triple(_) => match relationship(t) {
            Some((Some(r), ..)) => f(&r),
            _ => Ok(()),
        },
        Term::Literal(l) => {
            if l.datatype().as_str() == sparkles_core::sparql::cypher::LIST {
                for item in list_terms(l.value())?.iter().flatten() {
                    want_term(item, f)?;
                }
            }
            Ok(())
        }
    }
}

/// The terms of a list value, `None` for null.
pub(crate) fn list_terms(lex: &str) -> Result<Vec<Option<Term>>> {
    let bad = || CypherError::Engine(sparkles_core::Error::Invalid("malformed list value".into()));
    list_items(lex)
        .ok_or_else(bad)?
        .into_iter()
        .map(|item| match item {
            "null" => Ok(None),
            item => Term::from_str(item).map(Some).map_err(|_| bad()),
        })
        .collect()
}

/// The value of a constant row of an `UNWIND` of maps.
pub(crate) fn row_value<'c>(rows: &'c [Const], cell: Option<&Term>) -> Option<&'c Const> {
    match cell {
        Some(Term::Literal(l)) => l.value().parse::<usize>().ok().and_then(|i| rows.get(i)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_range_matches_whole_subtags() {
        assert!(in_range("de-AT", "de"));
        assert!(in_range("DE", "de"));
        assert!(!in_range("den", "de"));
        assert!(!in_range("en", "de"));
    }

    #[test]
    fn list_terms_read_back_nested_values() {
        let l = "[<urn:a> null \"x y\"@en <<( <urn:s> <urn:p> _:b1 )>>]";
        let t = list_terms(l).unwrap();
        assert_eq!(t.len(), 4);
        assert_eq!(t[1], None);
        assert!(relationship(t[3].as_ref().unwrap()).is_some());
        assert!(list_terms("[<urn:a").is_err());
    }
}
