//! The reads that complete a batch of rows (spec F01 §6.3): the labels and properties of
//! returned nodes, the properties of returned relationships, and the properties that only
//! the final `RETURN` names. They go through the snapshot, graph view and account of the
//! query itself, and nothing here grows before the account has admitted it.

use crate::compile::{Entry, Plan, Shape, alg, select};
use crate::error::{CypherError, Notification, Pos, Result};
use crate::meter::Meter;
use crate::names::{Names, Role};
use crate::read::Reader;
use crate::row::{
    Entity, Form, Node, Path, Relationship, Value, admit, bytes, relationship, text_bytes,
};
use crate::run::Prepared;
use crate::value::{Const, Seen};
use oxrdf::vocab::{rdf, rdfs};
use oxrdf::{Literal, NamedNode, Term, Variable};
use spargebra::algebra::{GraphPattern, OrderExpression};
use spargebra::term::GroundTerm;
use sparkles_core::sparql::cypher::{LIST, list_items};
use sparkles_core::sparql::output::OwnedRow;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

/// How many subjects one lookup reads.
const BATCH: usize = 4096;

/// How many blank nodes one lookup reads. Each needs a branch of a `UNION`.
const BLANKS: usize = 128;

/// The bytes of an entry of a hash table: its share of a table that is up to half empty,
/// and of the smaller one it is copied from when the table grows.
const fn slot<T>() -> u64 {
    4 * (size_of::<T>() as u64 + 8)
}

/// The names of the IRIs that the rows show. An IRI has one name however often it occurs.
pub(crate) struct Shown {
    names: [HashMap<NamedNode, (Arc<str>, Value)>; 3],
    held: Meter,
}

impl Shown {
    pub fn new(held: Meter) -> Shown {
        Shown {
            names: Default::default(),
            held,
        }
    }

    /// The name, and the name as a value.
    fn get(&mut self, names: &Names, role: Role, iri: &NamedNode) -> Result<(Arc<str>, Value)> {
        let table = &mut self.names[match role {
            Role::Label => 0,
            Role::Type => 1,
            Role::Key => 2,
        }];
        if let Some(n) = table.get(iri) {
            return Ok(n.clone());
        }
        let name = names.show(role, iri);
        self.held.add(
            slot::<(NamedNode, (Arc<str>, Value))>()
                + (iri.as_str().len() + 2 * name.len() + 256) as u64,
        )?;
        let shown = (
            Arc::from(name.as_str()),
            Value::Literal(Arc::new(Literal::new_simple_literal(name))),
        );
        table.insert(iri.clone(), shown.clone());
        Ok(shown)
    }
}

/// The cells of a row by their variables.
#[derive(Clone, Copy)]
struct Row<'a> {
    columns: &'a HashMap<Variable, usize>,
    cells: &'a [Option<Term>],
}

impl<'a> Row<'a> {
    fn get(self, v: &Variable) -> Option<&'a Term> {
        self.columns
            .get(v)
            .and_then(|i| self.cells.get(*i))
            .and_then(Option::as_ref)
    }

    fn text(self, s: &Shape) -> Option<&'a str> {
        match s {
            Shape::Cell(v) => match self.get(v) {
                Some(Term::Literal(l)) => Some(l.value()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The shapes of the part of the `UNION` that the row comes from.
    fn shapes<'p>(self, plan: &'p Plan) -> &'p [Shape] {
        let part = plan
            .part
            .as_ref()
            .and_then(|v| self.get(v))
            .and_then(|t| match t {
                Term::Literal(l) => l.value().parse::<usize>().ok(),
                _ => None,
            })
            .unwrap_or(0);
        plan.shapes.get(part).map_or(&[], Vec::as_slice)
    }
}

/// The reads of properties that wait for the returned rows, for their messages.
pub(crate) fn late_reads(plan: &Plan) -> Vec<(NamedNode, Pos, String)> {
    fn walk(s: &Shape, out: &mut Vec<(NamedNode, Pos, String)>) {
        match s {
            Shape::Late { key, pos, text, .. } => out.push((key.clone(), *pos, text.clone())),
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
    let mut out = Vec::new();
    for s in plan.shapes.iter().flatten() {
        walk(s, &mut out);
    }
    out
}

/// The subjects whose properties a batch needs.
#[derive(Default)]
struct Wanted {
    entities: HashSet<Term>,
    late: HashMap<NamedNode, HashSet<Term>>,
}

impl Wanted {
    fn entity(&mut self, t: &Term, held: &mut Meter) -> Result<()> {
        if !self.entities.contains(t) {
            held.add(bytes(t).saturating_add(slot::<Term>()))?;
            self.entities.insert(t.clone());
        }
        Ok(())
    }

    /// Note the subjects of a shape. With `whole`, a returned node or relationship is
    /// read with its labels and properties.
    fn shape(&mut self, s: &Shape, row: Row<'_>, whole: bool, held: &mut Meter) -> Result<()> {
        match s {
            Shape::Const(_) | Shape::Row(..) => {}
            Shape::Cell(v) | Shape::Path(v) => {
                if let Some(t) = row.get(v).filter(|_| whole) {
                    self.term(t, held)?;
                }
            }
            Shape::Late { subject, key, .. } => {
                if let Some(t) = row.get(subject) {
                    if !self.late.contains_key(key) {
                        held.add(slot::<(NamedNode, HashSet<Term>)>() + key.as_str().len() as u64)?;
                        self.late.insert(key.clone(), HashSet::new());
                    }
                    if let Some(set) = self.late.get_mut(key)
                        && !set.contains(t)
                    {
                        held.add(bytes(t).saturating_add(slot::<Term>()))?;
                        set.insert(t.clone());
                    }
                }
            }
            Shape::Properties { subject: v, .. }
            | Shape::Keys { subject: v, .. }
            | Shape::Labels(v) => {
                if let Some(t) = row.get(v) {
                    self.entity(t, held)?;
                }
            }
            // the arguments of split() are strings
            Shape::Split(..) => {}
            Shape::List(l) => {
                for s in l {
                    self.shape(s, row, whole, held)?;
                }
            }
            Shape::Map(_, m) => {
                for e in m {
                    match e {
                        // a map is JSON in every format
                        Entry::Key(_, s) => self.shape(s, row, true, held)?,
                        Entry::All(v) => {
                            if let Some(t) = row.get(v) {
                                self.entity(t, held)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The subjects of a value: a node itself, the reifier of a relationship, and those
    /// of a list's elements.
    fn term(&mut self, t: &Term, held: &mut Meter) -> Result<()> {
        match t {
            Term::NamedNode(_) | Term::BlankNode(_) => self.entity(t, held),
            Term::Triple(_) => match relationship(t) {
                Some((Some(r), ..)) => self.entity(&r, held),
                _ => Ok(()),
            },
            Term::Literal(l) if is_list(l) => {
                let mut scratch = Meter::new(held.budget())?;
                for item in items(l, &mut scratch)? {
                    if let Some(t) = element(item, &mut scratch)? {
                        self.term(&t, held)?;
                    }
                }
                Ok(())
            }
            Term::Literal(_) => Ok(()),
        }
    }
}

fn is_list(l: &Literal) -> bool {
    l.datatype().as_str() == LIST
}

fn malformed() -> CypherError {
    CypherError::Engine(sparkles_core::Error::Invalid("malformed list value".into()))
}

/// The texts of a list's elements.
fn items<'l>(l: &'l Literal, held: &mut Meter) -> Result<Vec<&'l str>> {
    // a space separates two elements, and the vector doubles
    let most = l.value().bytes().filter(|b| *b == b' ').count() + 1;
    held.many(most, 2 * size_of::<&str>())?;
    list_items(l.value()).ok_or_else(malformed)
}

/// The term of a list's element, `None` for null.
fn element(item: &str, held: &mut Meter) -> Result<Option<Term>> {
    if item == "null" {
        return Ok(None);
    }
    held.many(1, item.len() + 256)?;
    Term::from_str(item).map(Some).map_err(|_| malformed())
}

/// The labels and properties of a subject as they are read.
#[derive(Default)]
struct Draft {
    labels: Vec<(Arc<str>, Value)>,
    /// the values of each property in SPARQL's order
    props: Vec<((Arc<str>, Value), Vec<Value>)>,
}

impl Draft {
    fn finish(mut self, held: &mut Meter) -> Result<Entity> {
        self.labels.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        self.props.sort_by(|a, b| a.0.0.cmp(&b.0.0));
        let values: usize = self.props.iter().map(|(_, v)| v.len()).sum();
        held.many(
            self.labels.len() + 4 * self.props.len() + values,
            2 * size_of::<Value>(),
        )?;
        let labels: Vec<Value> = self.labels.into_iter().map(|(_, v)| v).collect();
        let keys: Vec<Value> = self.props.iter().map(|((_, v), _)| v.clone()).collect();
        let properties: Vec<(Arc<str>, Value)> = self
            .props
            .into_iter()
            .map(|((name, _), mut values)| {
                // a property with several values is a list of them
                let v = if values.len() == 1 {
                    values.remove(0)
                } else {
                    Value::List(values.into())
                };
                (name, v)
            })
            .collect();
        Ok(Entity {
            labels: labels.into(),
            keys: keys.into(),
            properties: properties.into(),
        })
    }
}

/// What the values of one batch are made from.
struct Page<'a> {
    names: &'a Names,
    shown: &'a mut Shown,
    prepared: &'a Prepared,
    entities: HashMap<Term, Arc<Entity>>,
    late: HashMap<NamedNode, HashMap<Term, Vec<Arc<Literal>>>>,
    /// the lists and maps of constants already made, by their address
    constants: HashMap<usize, Value>,
    held: Meter,
}

/// The typed rows of `lines`, with everything their values need. The notes gain what the
/// reads find, and the meter that comes back pays for the rows.
pub(crate) fn complete(
    prepared: &Prepared,
    columns: &HashMap<Variable, usize>,
    reads: &[(NamedNode, Pos, String)],
    lines: Vec<OwnedRow>,
    whole: bool,
    shown: &mut Shown,
    notes: &mut Vec<Notification>,
) -> Result<(Vec<Vec<Value>>, Meter)> {
    let plan = &prepared.plan;
    let budget = &prepared.reader.budget;
    let mut page = Page {
        names: &prepared.names,
        shown,
        prepared,
        entities: HashMap::new(),
        late: HashMap::new(),
        constants: HashMap::new(),
        held: Meter::new(budget)?,
    };
    {
        // the sets of subjects go before the rows are built
        let mut held = Meter::new(budget)?;
        let mut wanted = Wanted::default();
        for line in &lines {
            held.tick()?;
            let row = Row {
                columns,
                cells: line.values(),
            };
            for s in row.shapes(plan) {
                wanted.shape(s, row, whole, &mut held)?;
            }
        }
        page.read_late(&wanted)?;
        page.report(reads, notes)?;
        page.read_entities(&wanted)?;
    }
    let width = plan.fields.len();
    page.held.many(
        lines.len(),
        size_of::<Vec<Value>>() + width * size_of::<Value>(),
    )?;
    let mut rows = Vec::with_capacity(lines.len());
    // the values share constants and nodes, so few bytes can hold a large text
    let mut sizes = Meter::new(budget)?;
    let mut seen = Seen::default();
    for line in lines {
        let row = Row {
            columns,
            cells: line.values(),
        };
        let mut out = Vec::with_capacity(width);
        for s in row.shapes(plan) {
            let v = page.value(s, row, whole)?;
            admit(&v, Form::Json, &mut seen, &mut sizes)?;
            out.push(v);
        }
        rows.push(out);
    }
    Ok((rows, page.held))
}

impl Page<'_> {
    /// Read the values of the properties that wait for the returned rows.
    fn read_late(&mut self, wanted: &Wanted) -> Result<()> {
        for (key, subjects) in &wanted.late {
            let mut found: HashMap<Term, Vec<Arc<Literal>>> = HashMap::new();
            let held = &mut self.held;
            lookup(
                &self.prepared.reader,
                subjects,
                Some(key),
                &mut |s, _, v, _| {
                    let Term::Literal(l) = v else { return Ok(()) };
                    held.add(text_bytes(l) + 2 * size_of::<Value>() as u64)?;
                    if let Some(values) = found.get_mut(s) {
                        values.push(Arc::new(l.clone()));
                    } else {
                        held.add(bytes(s).saturating_add(slot::<(Term, Vec<Value>)>()))?;
                        found.insert(s.clone(), vec![Arc::new(l.clone())]);
                    }
                    Ok(())
                },
            )?;
            self.late.insert(key.clone(), found);
        }
        Ok(())
    }

    /// Notify of, or refuse, the late properties with several values.
    fn report(
        &self,
        reads: &[(NamedNode, Pos, String)],
        notes: &mut Vec<Notification>,
    ) -> Result<()> {
        for (key, pos, text) in reads {
            let Some(found) = self.late.get(key) else {
                continue;
            };
            // the node of the message does not depend on the order of the table
            let several = found
                .iter()
                .filter(|(_, v)| self.prepared.preferred(v).nth(1).is_some())
                .map(|(s, _)| (s.to_string(), s))
                .min_by(|a, b| a.0.cmp(&b.0));
            if let Some((_, node)) = several {
                self.prepared.several(notes, key, text, *pos, Some(node))?;
            }
        }
        Ok(())
    }

    fn read_entities(&mut self, wanted: &Wanted) -> Result<()> {
        let mut drafts: HashMap<Term, Draft> = HashMap::new();
        let mut scratch = Meter::new(self.held.budget())?;
        let (names, shown, held) = (self.names, &mut *self.shown, &mut self.held);
        lookup(
            &self.prepared.reader,
            &wanted.entities,
            None,
            &mut |s, p, v, class| {
                if !drafts.contains_key(s) {
                    scratch.add(bytes(s).saturating_add(slot::<(Term, Draft)>()))?;
                    drafts.insert(s.clone(), Draft::default());
                }
                let Some(draft) = drafts.get_mut(s) else {
                    return Ok(());
                };
                match v {
                    Term::NamedNode(c) if class => {
                        if c.as_ref() != rdfs::RESOURCE {
                            scratch.many(2, size_of::<(Arc<str>, Value)>())?;
                            draft.labels.push(shown.get(names, Role::Label, c)?);
                        }
                    }
                    // a literal object of `rdf:type` is neither a label nor a value
                    Term::Literal(l) if !class => {
                        held.add(text_bytes(l))?;
                        scratch.many(2, size_of::<Value>())?;
                        let value = Value::Literal(Arc::new(l.clone()));
                        let name = shown.get(names, Role::Key, p)?;
                        match draft.props.iter_mut().find(|((n, _), _)| *n == name.0) {
                            Some((_, values)) => values.push(value),
                            None => {
                                scratch.many(2, 8 * size_of::<Value>())?;
                                draft.props.push((name, vec![value]));
                            }
                        }
                    }
                    _ => {}
                }
                Ok(())
            },
        )?;
        self.held.add(
            drafts
                .keys()
                .map(|s| bytes(s).saturating_add(slot::<(Term, Arc<Entity>)>()))
                .fold(0, u64::saturating_add),
        )?;
        self.entities.reserve(drafts.len());
        for (s, d) in drafts {
            let e = d.finish(&mut self.held)?;
            self.entities.insert(s, Arc::new(e));
        }
        Ok(())
    }

    fn value(&mut self, s: &Shape, row: Row<'_>, whole: bool) -> Result<Value> {
        Ok(match s {
            Shape::Const(c) => self.constant(c)?,
            Shape::Cell(v) => match row.get(v) {
                None => Value::Null,
                Some(t) => self.term(t, whole)?,
            },
            Shape::Path(v) => match row.get(v) {
                None => Value::Null,
                Some(t) => match self.term(t, whole)? {
                    Value::List(elements) => {
                        self.held.many(1, size_of::<Path>() + 16)?;
                        Value::Path(Arc::new(Path { elements }))
                    }
                    other => other,
                },
            },
            Shape::Late { subject, key, .. } => row
                .get(subject)
                .and_then(|t| self.late.get(key)?.get(t))
                .and_then(|values| self.prepared.preferred(values).next())
                .map_or(Value::Null, |l| Value::Literal(l.clone())),
            Shape::Row(v, rows) => match row.get(v) {
                Some(Term::Literal(l)) => {
                    match l
                        .value()
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| rows.values.get(i))
                    {
                        Some(c) => self.constant(c)?,
                        None => Value::Null,
                    }
                }
                _ => Value::Null,
            },
            Shape::Labels(v) => match row.get(v) {
                None => Value::Null,
                Some(t) => Value::List(self.entity(t).labels.clone()),
            },
            Shape::Keys { subject, owner } => match row.get(owner) {
                None => Value::Null,
                Some(_) => Value::List(self.subject(row, subject).keys.clone()),
            },
            Shape::Properties { subject, owner } => match row.get(owner) {
                None => Value::Null,
                Some(_) => Value::Map(self.subject(row, subject).properties.clone()),
            },
            Shape::Split(a, b) => match (row.text(a), row.text(b)) {
                (Some(text), Some(by)) => self.split(text, by)?,
                _ => Value::Null,
            },
            Shape::List(l) => {
                self.held.many(l.len(), 2 * size_of::<Value>())?;
                let mut out = Vec::with_capacity(l.len());
                for s in l {
                    out.push(self.value(s, row, whole)?);
                }
                Value::List(out.into())
            }
            Shape::Map(guard, entries) => {
                if guard.as_ref().is_some_and(|g| row.get(g).is_none()) {
                    return Ok(Value::Null);
                }
                let mut out: Vec<(Arc<str>, Value)> = Vec::new();
                for e in entries {
                    match e {
                        Entry::Key(k, s) => {
                            self.held.many(1, k.len() + 32)?;
                            let v = self.value(s, row, true)?;
                            self.put(&mut out, Arc::from(k.as_str()), v)?;
                        }
                        Entry::All(v) => {
                            let e = self.subject(row, v);
                            for (k, v) in &*e.properties {
                                self.put(&mut out, k.clone(), v.clone())?;
                            }
                        }
                    }
                }
                Value::Map(out.into())
            }
        })
    }

    /// Add an entry to a map. A later entry replaces an earlier one of its name.
    fn put(&mut self, out: &mut Vec<(Arc<str>, Value)>, k: Arc<str>, v: Value) -> Result<()> {
        if let Some((_, old)) = out.iter_mut().find(|(l, _)| *l == k) {
            *old = v;
            return Ok(());
        }
        self.held.many(1, 3 * size_of::<(Arc<str>, Value)>())?;
        out.push((k, v));
        Ok(())
    }

    fn entity(&self, t: &Term) -> Arc<Entity> {
        self.entities.get(t).cloned().unwrap_or_default()
    }

    fn subject(&self, row: Row<'_>, v: &Variable) -> Arc<Entity> {
        row.get(v).map(|t| self.entity(t)).unwrap_or_default()
    }

    fn split(&mut self, text: &str, by: &str) -> Result<Value> {
        let count = if by.is_empty() {
            text.chars().count()
        } else {
            text.split(by).count()
        };
        self.held.many(count, 2 * size_of::<Value>() + 160)?;
        self.held.add(text.len() as u64)?;
        let part = |p: String| Value::Literal(Arc::new(Literal::new_simple_literal(p)));
        let mut out = Vec::with_capacity(count);
        if by.is_empty() {
            for c in text.chars() {
                self.held.tick()?;
                out.push(part(c.to_string()));
            }
        } else {
            for p in text.split(by) {
                self.held.tick()?;
                out.push(part(p.to_string()));
            }
        }
        Ok(Value::List(out.into()))
    }

    /// A constant as a value. A list or map is made once for the batch.
    fn constant(&mut self, c: &Const) -> Result<Value> {
        let address = match c {
            Const::Null => return Ok(Value::Null),
            Const::List(l) if !l.is_empty() => l.as_ptr().addr(),
            Const::Map(m) if !m.is_empty() => m.as_ptr().addr(),
            _ => 0,
        };
        if address != 0
            && let Some(v) = self.constants.get(&address)
        {
            return Ok(v.clone());
        }
        let made = match c {
            Const::List(l) => {
                self.held.many(l.len(), 2 * size_of::<Value>())?;
                let mut out = Vec::with_capacity(l.len());
                for c in &**l {
                    out.push(self.constant(c)?);
                }
                Value::List(out.into())
            }
            Const::Map(m) => {
                self.held
                    .many(m.len(), 2 * size_of::<(Arc<str>, Value)>())?;
                let mut out = Vec::with_capacity(m.len());
                for (k, c) in &**m {
                    out.push((k.clone(), self.constant(c)?));
                }
                Value::Map(out.into())
            }
            c => {
                self.held.add(c.scalar_weight() + 64)?;
                c.literal()
                    .map_or(Value::Null, |l| Value::Literal(Arc::new(l)))
            }
        };
        if address != 0 {
            self.held.add(slot::<(usize, Value)>())?;
            self.constants.insert(address, made.clone());
        }
        Ok(made)
    }

    /// The value of a cell. Without `whole` a list stays the literal that the SPARQL
    /// formats return.
    fn term(&mut self, t: &Term, whole: bool) -> Result<Value> {
        self.held.tick()?;
        Ok(match t {
            Term::Literal(l) if whole && is_list(l) => {
                let mut scratch = Meter::new(self.held.budget())?;
                let items = items(l, &mut scratch)?;
                self.held.many(items.len(), 2 * size_of::<Value>())?;
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(match element(item, &mut scratch)? {
                        None => Value::Null,
                        Some(t) => self.term(&t, whole)?,
                    });
                }
                Value::List(out.into())
            }
            Term::Literal(l) => {
                self.held.add(text_bytes(l))?;
                Value::Literal(Arc::new(l.clone()))
            }
            Term::NamedNode(_) | Term::BlankNode(_) => {
                self.held
                    .add(bytes(t).saturating_add(size_of::<Node>() as u64))?;
                Value::Node(Arc::new(Node {
                    term: t.clone(),
                    entity: self.entity(t),
                }))
            }
            Term::Triple(_) => {
                self.held.add(
                    bytes(t)
                        .saturating_mul(2)
                        .saturating_add(size_of::<Relationship>() as u64),
                )?;
                let Some((reifier, start, kind, end)) = relationship(t) else {
                    return Ok(Value::Triple(Arc::new(t.clone())));
                };
                let (kind, _) = self.shown.get(self.names, Role::Type, kind)?;
                Value::Relationship(Arc::new(Relationship {
                    term: t.clone(),
                    start,
                    end: end.clone(),
                    kind,
                    entity: reifier.map(|r| self.entity(&r)).unwrap_or_default(),
                }))
            }
        })
    }
}

/// Read the literal values of `key`, or every property and class, of the subjects. `f`
/// receives the subject, the predicate, the value and whether it is a class. The values
/// of one subject and predicate arrive in SPARQL's order.
fn lookup(
    reader: &Reader,
    subjects: &HashSet<Term>,
    key: Option<&NamedNode>,
    f: &mut dyn FnMut(&Term, &NamedNode, &Term, bool) -> Result<()>,
) -> Result<()> {
    let mut held = Meter::new(&reader.budget)?;
    held.many(subjects.len(), size_of::<&Term>())?;
    let (blank, named): (Vec<&Term>, Vec<&Term>) = subjects
        .iter()
        .partition(|t| matches!(t, Term::BlankNode(_)));
    for (batch, blanks) in named
        .chunks(BATCH)
        .map(|b| (b, false))
        .chain(blank.chunks(BLANKS).map(|b| (b, true)))
    {
        // the query that names the subjects
        let mut held = Meter::new(&reader.budget)?;
        for t in batch {
            held.add(bytes(t).saturating_mul(2).saturating_add(256))?;
        }
        let var = |n: &str| Variable::new_unchecked(n);
        let (s, p, v) = (var("s"), var("p"), var("v"));
        let mut seeds = Vec::new();
        let subjects = if blanks {
            let mut out: Option<GraphPattern> = None;
            for (i, t) in batch.iter().enumerate() {
                let seed = var(&format!("b{i}"));
                seeds.push((seed.as_str().to_string(), (*t).clone()));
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
                .filter_map(|t| match t {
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
        reader.each(&query, seeds, &mut |row| match (key, row) {
            (Some(k), [Some(s), Some(v)]) => f(s, k, v, false),
            (None, [Some(s), Some(v), Some(Term::NamedNode(p))]) => {
                f(s, p, v, p.as_ref() == rdf::TYPE)
            }
            _ => Ok(()),
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meter::unlimited;

    #[test]
    fn list_elements_read_back_nested_values() {
        let mut held = unlimited();
        let list = |t: &str| Literal::new_typed_literal(t, NamedNode::new_unchecked(LIST));
        let l = list("[<urn:a> null \"x y\"@en <<( <urn:s> <urn:p> _:b1 )>>]");
        let texts = items(&l, &mut held).unwrap();
        assert_eq!(texts.len(), 4);
        let mut t = Vec::new();
        for i in texts {
            t.push(element(i, &mut held).unwrap());
        }
        assert_eq!(t[1], None);
        assert!(relationship(t[3].as_ref().unwrap()).is_some());
        assert!(items(&list("[<urn:a"), &mut held).is_err());
    }
}
