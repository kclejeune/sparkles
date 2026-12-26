//! The planner (§6.2, §7.1): walks an operation's selection tree, after fragments,
//! `@skip` and `@include` are applied, and splits it into fetch groups. A group is one
//! SPARQL query; the number of groups depends on the document only. The walk also
//! measures depth, counts groups and estimates the nodes the response can hold, and
//! refuses a document over a limit before anything runs.

use crate::Compiled;
use crate::algebra;
use crate::cursor::{self, Cursor};
use crate::error::{Code, GqlError};
use crate::mapping::{FieldMap, RootKind, Target};
use crate::scalars::{RDF_TYPE, parse_id};
use apollo_compiler::ast::{Type, Value};
use apollo_compiler::collections::{HashSet as AHashSet, IndexMap};
use apollo_compiler::executable::{Field, Operation, Selection, SelectionSet};
use apollo_compiler::response::{JsonMap, JsonValue};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::{ExecutableDocument, Name};
use oxrdf::{NamedNode, Term};
use serde_json::{Map, Value as J};
use std::collections::HashMap;

/// The identity of a field selection: the address of its `executable::Field`, which the
/// executor hands back when it resolves the field.
pub type Key = usize;

pub fn key(f: &Field) -> Key {
    f as *const Field as usize
}

/// The server's ceilings, which a schema's `limits` may lower.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_depth: u32,
    pub max_nodes: u64,
    pub default_first: u32,
    pub max_first: u32,
    pub max_groups: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_depth: 12,
            max_nodes: 100_000,
            default_first: 100,
            max_first: 1000,
            max_groups: 64,
        }
    }
}

impl Limits {
    /// The server's ceilings lowered by a schema's limits.
    pub fn with(self, s: &crate::config::Limits) -> Limits {
        Limits {
            max_depth: s
                .max_depth
                .map_or(self.max_depth, |v| v.min(self.max_depth)),
            max_nodes: s
                .max_nodes
                .map_or(self.max_nodes, |v| v.min(self.max_nodes)),
            max_first: s
                .max_first
                .map_or(self.max_first, |v| v.min(self.max_first)),
            default_first: s
                .default_first
                .map_or(self.default_first, |v| v.min(self.default_first))
                .min(s.max_first.unwrap_or(u32::MAX).min(self.max_first)),
            max_groups: self.max_groups,
        }
    }
}

/// One key of an order: a predicate's value (`None`: the node itself), and the
/// direction.
#[derive(Clone, Debug)]
pub struct OrderKey {
    pub pred: Option<NamedNode>,
    pub desc: bool,
}

/// The slice of a connection or a list, before it is resolved against the count.
#[derive(Clone, Debug, Default)]
pub struct Window {
    pub after: Option<u64>,
    pub before: Option<u64>,
    pub first: Option<u64>,
    pub last: Option<u64>,
    pub offset: u64,
    /// the cursor hash of this field (connections)
    pub hash: String,
    /// the parent node the cursors name (nested connections)
    pub parent: Option<String>,
    /// one more item tells whether there is a next page (connections)
    pub connection: bool,
    /// the cursors are those of the same field on another type, which maps it to another
    /// predicate, so this mapping has no page
    pub foreign: bool,
}

/// The items a window reads of one ordered list, and what they say about its page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// the first item read, or with `from_end` the first item the page may hold
    pub start: u64,
    /// the most items on the page
    pub len: u64,
    /// the items are the last `len` of the list, read backwards
    pub from_end: bool,
    /// read one more item than the page holds
    probe: bool,
    /// the page is the last items of those read
    last: Option<u64>,
    /// the list goes on after the window, as a `before` cursor names an item there
    before: bool,
}

/// Which of the items read are the page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    pub items: std::ops::Range<usize>,
    /// the position of the first item of the page in the list
    pub base: u64,
    pub has_next: bool,
    pub has_prev: bool,
}

impl Window {
    /// The window counts from the end of the list, so its positions need the count.
    pub fn needs_count(&self) -> bool {
        self.last.is_some() && self.first.is_none() && self.before.is_none()
    }

    pub fn span(&self) -> Span {
        let start = self.after.unwrap_or(0).saturating_add(self.offset);
        if self.needs_count() {
            return Span {
                start,
                len: self.last.unwrap_or(0),
                from_end: true,
                probe: false,
                last: None,
                before: false,
            };
        }
        // the items before the `before` cursor's item
        let end = self.before.map(|b| b.saturating_sub(1));
        let first = self.first.map(|f| start.saturating_add(f));
        let (stop, open) = match (first, end) {
            (Some(f), Some(e)) if e <= f => (e, false),
            (Some(f), _) => (f, true),
            (None, e) => (e.unwrap_or(start), false),
        };
        let mut span = Span {
            start,
            len: stop.saturating_sub(start),
            from_end: false,
            probe: open && self.connection,
            last: None,
            before: self.before.is_some(),
        };
        if let Some(last) = self.last {
            if open {
                span.last = Some(last);
            } else {
                // the items up to a cursor exist, so the last ones are known
                span.start = start.max(stop.saturating_sub(last));
                span.len = stop.saturating_sub(span.start);
            }
        }
        span
    }
}

impl Span {
    /// The `OFFSET` and `LIMIT` of the read, in the order of the list or, with
    /// `from_end`, in the opposite one.
    pub fn slice(&self) -> (usize, Option<usize>) {
        let size = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
        if self.from_end {
            (0, Some(size(self.len)))
        } else {
            let fetch = self.len.saturating_add(u64::from(self.probe));
            (size(self.start), Some(size(fetch)))
        }
    }

    /// Place `n` items, which [`slice`](Self::slice) read of a list of `total`, in the
    /// order of the list.
    pub fn place(&self, n: usize, total: Option<u64>) -> Placed {
        if self.from_end {
            let first = total.unwrap_or(n as u64).saturating_sub(n as u64);
            let skip = self.start.saturating_sub(first).min(n as u64);
            let base = first + skip;
            return Placed {
                items: skip as usize..n,
                base,
                has_next: false,
                has_prev: base > 0,
            };
        }
        let len = usize::try_from(self.len).unwrap_or(usize::MAX);
        let more = n > len;
        let n = n.min(len);
        let skip = self.last.map_or(0, |l| {
            n.saturating_sub(usize::try_from(l).unwrap_or(usize::MAX))
        });
        let base = self.start.saturating_add(skip as u64);
        let end = base.saturating_add((n - skip) as u64);
        Placed {
            items: skip..n,
            base,
            has_next: more || self.before || total.is_some_and(|t| end < t),
            has_prev: base > 0,
        }
    }
}

#[derive(Clone, Debug)]
pub enum GroupKind {
    /// `t(id:)`: the node when it is a member of the type
    Lookup { ty: String, id: Term },
    /// `node(id:)`: the node when it appears in a visible triple
    Node { id: Term },
    /// `allT` and list root fields: a page of the members
    Collection {
        ty: String,
        filter: Option<J>,
        order: Vec<OrderKey>,
        window: Window,
        /// the group with the count of the members
        count: Option<usize>,
    },
    /// `totalCount`
    Count { ty: String, filter: Option<J> },
    /// `totalCount` of a nested connection, per parent node
    ChildCount {
        pred: NamedNode,
        inverse: bool,
        filter: Option<(String, J)>,
    },
    /// an object field of the parent group's nodes
    Child {
        pred: NamedNode,
        inverse: bool,
        /// the mapped type the filter applies to, with the filter
        filter: Option<(String, J)>,
        order: Vec<OrderKey>,
        /// the part of each parent's list that the field returns; `None` for a
        /// single-valued field, whose number of values decides its answer
        window: Option<Window>,
        /// the group with the count per parent
        count: Option<usize>,
    },
    /// the multi-valued value fields of the parent group's nodes
    Values,
}

/// How a field of a node is answered.
#[derive(Clone, Debug)]
pub enum FieldPlan {
    Id,
    /// a column of single values of the node's group
    Single {
        col: usize,
        field: FieldMap,
        lang: Vec<String>,
    },
    /// a field of the values group
    Multi {
        fno: usize,
        field: FieldMap,
        lang: Vec<String>,
        first: u64,
        offset: u64,
        desc: bool,
    },
    /// an object field: a child group
    Object {
        group: usize,
        field: FieldMap,
    },
    /// the connection of an object field: a child group, and a count per parent
    Connection {
        group: usize,
        count: Option<usize>,
    },
    /// `Resource._types`
    Types {
        fno: usize,
    },
}

/// A field of a values group.
#[derive(Clone, Debug)]
pub struct ValueField {
    pub pred: NamedNode,
    pub desc: bool,
    /// the most values of a node the field can use, in its order; `None` when a
    /// language preference picks among them
    pub limit: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Group {
    /// the field's path in the document, such as `allPerson.nodes.knows`
    pub path: String,
    pub parent: Option<usize>,
    pub kind: GroupKind,
    /// predicates of the single-valued value columns
    pub singles: Vec<NamedNode>,
    /// object types whose membership decides a node's type (abstract fields)
    pub flags: Vec<String>,
    /// the values group of this group's nodes
    pub values: Option<usize>,
    /// a values group's fields, by field number
    pub vfields: Vec<ValueField>,
    /// how each field of each concrete type is answered
    pub fields: HashMap<String, HashMap<Key, FieldPlan>>,
    /// the declared type is an object type, so every node has it
    pub concrete: bool,
    /// the declared type of the nodes: an object type, an interface, a union or `Node`
    pub declared: String,
}

impl Group {
    fn new(path: String, parent: Option<usize>, kind: GroupKind, declared: &str) -> Group {
        Group {
            path,
            parent,
            kind,
            singles: Vec::new(),
            flags: Vec::new(),
            values: None,
            vfields: Vec::new(),
            fields: HashMap::new(),
            concrete: false,
            declared: declared.to_string(),
        }
    }
}

/// A root field of the operation.
#[derive(Clone, Debug)]
pub enum RootPlan {
    /// a deleted node's id
    Deleted(String),
    Lookup {
        group: usize,
    },
    Node {
        group: usize,
    },
    List {
        group: usize,
    },
    Connection {
        group: usize,
        count: Option<usize>,
    },
}

pub struct Plan {
    pub groups: Vec<Group>,
    pub roots: HashMap<Key, RootPlan>,
    /// the commit the request's cursors name
    pub commit: Option<u64>,
    pub depth: u32,
    pub estimate: u64,
}

/// What an object field reads: its predicate, whether that is inverted, and the target
/// type. Types that implement one interface may map a field to different edges.
type Edge = (NamedNode, bool, Option<String>);

/// What identifies a child group: its parent group, its fields and what they read.
type ChildKey = (usize, Vec<Key>, Edge);

fn edge_of(field: &FieldMap) -> Edge {
    let target = match &field.target {
        Target::Object(t) => Some(t.clone()),
        _ => None,
    };
    (field.predicate.clone(), field.inverse, target)
}

/// The identity of a connection field in the hash of its cursors, which tells apart what
/// [`edge_of`] does. Fields of one name on two types may read different predicates or
/// have different targets.
fn connection_id(name: &str, field: &FieldMap) -> String {
    let (predicate, inverse, target) = edge_of(field);
    format!(
        "{name}\0{}{}\0{}",
        if inverse { "^" } else { "" },
        predicate.as_str(),
        target.as_deref().unwrap_or_default()
    )
}

pub struct Planner<'a> {
    pub c: &'a Compiled,
    pub doc: &'a ExecutableDocument,
    pub vars: &'a JsonMap,
    pub limits: Limits,
    plan: Plan,
    /// child groups already planned for a selection, by its fields, parent group and
    /// mapping, with their count groups
    children: HashMap<ChildKey, (usize, Option<usize>)>,
    /// asked before argument values are copied into the plan
    pub(crate) charge: Charge<'a>,
    /// the largest contribution to the estimate, and its path
    biggest: (u64, String),
}

fn too_complex(msg: String, limit: u64, estimate: u64, path: &str) -> GqlError {
    GqlError::new(Code::TooComplex, msg)
        .with("limit", limit)
        .with("estimate", estimate)
        .with("path", path)
}

fn bad_input(msg: impl Into<String>, f: &Field, doc: &ExecutableDocument) -> GqlError {
    GqlError::new(Code::BadUserInput, msg).at(location(f, doc))
}

pub fn location(f: &Field, doc: &ExecutableDocument) -> Option<(usize, usize)> {
    f.name
        .location()
        .and_then(|l| l.line_column(&doc.sources))
        .map(|lc| (lc.line, lc.column))
}

/// Admits the bytes of a copy before it is made.
pub type Charge<'a> = &'a dyn Fn(u64) -> sparkles_core::Result<()>;

fn uncharged(_: u64) -> sparkles_core::Result<()> {
    Ok(())
}

/// The charge of a JSON value's slot in a list or an object, with room to grow.
const SLOT: u64 = 4 * size_of::<J>() as u64;

/// The charge of a copy of `v`.
pub(crate) fn json_size(v: &J) -> u64 {
    SLOT + match v {
        J::String(s) => s.len() as u64,
        J::Array(a) => a.iter().map(json_size).sum(),
        J::Object(o) => object_size(o),
        _ => 0,
    }
}

pub(crate) fn object_size(o: &Map<String, J>) -> u64 {
    o.iter().map(|(k, v)| k.len() as u64 + json_size(v)).sum()
}

/// A copy of a variable's value, charged as it grows.
fn variable_json(v: &JsonValue, charge: Charge<'_>) -> sparkles_core::Result<J> {
    charge(SLOT)?;
    Ok(match v {
        JsonValue::Null => J::Null,
        JsonValue::Bool(b) => J::Bool(*b),
        JsonValue::Number(n) => J::Number(n.clone()),
        JsonValue::String(s) => {
            charge(s.as_str().len() as u64)?;
            J::String(s.as_str().to_string())
        }
        JsonValue::Array(a) => {
            let mut out = Vec::new();
            for v in a {
                out.push(variable_json(v, charge)?);
            }
            J::Array(out)
        }
        JsonValue::Object(o) => {
            let mut out = Map::new();
            for (k, v) in o.iter() {
                charge(k.as_str().len() as u64)?;
                out.insert(k.as_str().to_string(), variable_json(v, charge)?);
            }
            J::Object(out)
        }
    })
}

/// A JSON value of an argument: variables replaced by their coerced values, enum values
/// as strings. `None` for a variable without a value. Each use of a variable is a copy
/// with a charge of its own.
fn value_json(v: &Value, vars: &JsonMap, charge: Charge<'_>) -> sparkles_core::Result<Option<J>> {
    if let Value::Variable(n) = v {
        return vars
            .get(n.as_str())
            .map(|v| variable_json(v, charge))
            .transpose();
    }
    charge(SLOT)?;
    Ok(Some(match v {
        Value::Null | Value::Variable(_) => J::Null,
        Value::Enum(e) => {
            charge(e.as_str().len() as u64)?;
            J::String(e.to_string())
        }
        Value::String(s) => {
            charge(s.len() as u64)?;
            J::String(s.clone())
        }
        Value::Float(f) => match f.try_to_f64() {
            Ok(n) => serde_json::Number::from_f64(n)
                .map(J::Number)
                .unwrap_or(J::Null),
            Err(_) => return Ok(None),
        },
        Value::Int(i) => match i.as_str().parse::<i64>() {
            Ok(n) => J::from(n),
            Err(_) => {
                charge(i.as_str().len() as u64)?;
                J::String(i.as_str().to_string())
            }
        },
        Value::Boolean(b) => J::Bool(*b),
        Value::List(l) => {
            let mut out = Vec::new();
            for x in l {
                out.push(value_json(x, vars, charge)?.unwrap_or(J::Null));
            }
            J::Array(out)
        }
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, x) in o {
                if let Some(x) = value_json(x, vars, charge)? {
                    charge(k.as_str().len() as u64)?;
                    out.insert(k.to_string(), x);
                }
            }
            J::Object(out)
        }
    }))
}

/// A field's argument values: the given ones, and the defaults of the others.
pub fn arguments(
    f: &Field,
    vars: &JsonMap,
    charge: Charge<'_>,
) -> sparkles_core::Result<Map<String, J>> {
    let mut out = Map::new();
    for def in &f.definition.arguments {
        let mut v = None;
        if let Some(a) = f.arguments.iter().find(|a| a.name == def.name) {
            v = value_json(&a.value, vars, charge)?;
        }
        if v.is_none()
            && let Some(d) = &def.default_value
        {
            v = value_json(d, vars, charge)?;
        }
        if let Some(v) = v {
            out.insert(def.name.to_string(), v);
        }
    }
    Ok(out)
}

/// Check the arguments of every field an operation may resolve, as the executor coerces
/// them. The executor runs after a mutation has committed, which is too late to refuse a
/// null or absent variable where the schema needs a value. Fragments are checked whether
/// or not their type condition holds for a node.
pub(crate) fn check_arguments(
    c: &Compiled,
    doc: &ExecutableDocument,
    op: &Operation,
    vars: &JsonMap,
) -> Result<(), GqlError> {
    let mut check = ArgumentCheck {
        c,
        doc,
        vars,
        fragments: AHashSet::default(),
        path: Vec::new(),
    };
    check.selections(&op.selection_set)
}

struct ArgumentCheck<'a> {
    c: &'a Compiled,
    doc: &'a ExecutableDocument,
    vars: &'a JsonMap,
    /// the fragments checked so far, which each need one check
    fragments: AHashSet<&'a Name>,
    /// the response keys down to the current field
    path: Vec<J>,
}

impl<'a> ArgumentCheck<'a> {
    fn selections(&mut self, set: &'a SelectionSet) -> Result<(), GqlError> {
        for sel in &set.selections {
            if eval_if(sel, "skip", self.vars).unwrap_or(false)
                || !eval_if(sel, "include", self.vars).unwrap_or(true)
            {
                continue;
            }
            match sel {
                Selection::Field(f) => {
                    self.path.push(f.response_key().as_str().into());
                    self.field(f).map_err(|e| {
                        let mut e = bad_input(e, f, self.doc);
                        e.path.clone_from(&self.path);
                        e
                    })?;
                    self.selections(&f.selection_set)?;
                    self.path.pop();
                }
                Selection::FragmentSpread(s) => {
                    if self.fragments.insert(&s.fragment_name)
                        && let Some(fragment) = self.doc.fragments.get(&s.fragment_name)
                    {
                        self.selections(&fragment.selection_set)?;
                    }
                }
                Selection::InlineFragment(i) => self.selections(&i.selection_set)?,
            }
        }
        Ok(())
    }

    fn field(&self, f: &Field) -> Result<(), String> {
        for def in &f.definition.arguments {
            let given = f
                .arguments
                .iter()
                .find(|a| a.name == def.name)
                .map(|a| a.value.as_ref())
                // an argument whose variable has no value is one that is not given
                .filter(
                    |v| !matches!(v, Value::Variable(n) if !self.vars.contains_key(n.as_str())),
                );
            match given {
                Some(v) => self.value(&format_args!("argument {}", def.name), &def.ty, v)?,
                None if def.ty.is_non_null() && def.default_value.is_none() => {
                    return Err(format!("argument {} needs a value", def.name));
                }
                None => {}
            }
        }
        Ok(())
    }

    /// Check a value of the document. A variable's value was coerced to the variable's
    /// type, which validation compared with this place, so only its nullness is open.
    fn value(&self, what: &std::fmt::Arguments<'_>, ty: &Type, v: &Value) -> Result<(), String> {
        let null = match v {
            Value::Null => Some("null"),
            Value::Variable(n) => match self.vars.get(n.as_str()) {
                None => Some("a variable without a value"),
                Some(v) if v.is_null() => Some("a null variable"),
                Some(_) => return Ok(()),
            },
            _ => None,
        };
        if let Some(null) = null {
            return if ty.is_non_null() {
                Err(format!("{what} is {ty}, so it does not take {null}"))
            } else {
                Ok(())
            };
        }
        let name = match ty {
            Type::List(item) | Type::NonNullList(item) => {
                return match v {
                    Value::List(l) => l.iter().try_for_each(|v| self.value(what, item, v)),
                    // GraphQL takes a single value where a list is expected
                    v => self.value(what, item, v),
                };
            }
            Type::Named(n) | Type::NonNullNamed(n) => n,
        };
        match (self.c.api.types.get(name), v) {
            (Some(ExtendedType::InputObject(t)), Value::Object(o)) => {
                let given: HashMap<&Name, &Value> =
                    o.iter().map(|(k, v)| (k, v.as_ref())).collect();
                for (k, def) in &t.fields {
                    let what = format_args!("input field {name}.{k}");
                    match given.get(k) {
                        Some(v) => self.value(&what, &def.ty, v)?,
                        None if def.ty.is_non_null() && def.default_value.is_none() => {
                            return Err(format!("{what} needs a value"));
                        }
                        None => {}
                    }
                }
                Ok(())
            }
            (Some(ExtendedType::InputObject(_)), _) => {
                Err(format!("{what} takes an input object of type {name}"))
            }
            (_, Value::Int(n)) => number(what, n.as_str()),
            (_, Value::Float(n)) => number(what, n.as_str()),
            _ => Ok(()),
        }
    }
}

/// The executor refuses a number that JSON cannot hold.
fn number(what: &std::fmt::Arguments<'_>, n: &str) -> Result<(), String> {
    n.parse::<serde_json::Number>()
        .map(drop)
        .map_err(|_| format!("{what}: {n} is out of range"))
}

fn has_total(parts: &IndexMap<&Name, Vec<&Field>>) -> bool {
    parts.values().flatten().any(|f| f.name == "totalCount")
}

fn eval_if(sel: &Selection, directive: &str, vars: &JsonMap) -> Option<bool> {
    match sel
        .directives()
        .get(directive)?
        .specified_argument_by_name("if")?
        .as_ref()
    {
        Value::Boolean(b) => Some(*b),
        Value::Variable(v) => vars.get(v.as_str())?.as_bool(),
        _ => None,
    }
}

impl<'a> Planner<'a> {
    pub fn new(
        c: &'a Compiled,
        doc: &'a ExecutableDocument,
        vars: &'a JsonMap,
        limits: Limits,
    ) -> Self {
        Planner {
            c,
            doc,
            vars,
            limits,
            plan: Plan {
                groups: Vec::new(),
                roots: HashMap::new(),
                commit: None,
                depth: 0,
                estimate: 0,
            },
            children: HashMap::new(),
            charge: &uncharged,
            biggest: (0, String::new()),
        }
    }

    /// CollectFields of the GraphQL specification, as the executor applies it.
    pub fn collect<'d>(
        &self,
        ty: &str,
        selections: &[&'d Selection],
        visited: &mut AHashSet<&'d Name>,
        out: &mut IndexMap<&'d Name, Vec<&'d Field>>,
    ) where
        'a: 'd,
    {
        for sel in selections {
            if eval_if(sel, "skip", self.vars).unwrap_or(false)
                || !eval_if(sel, "include", self.vars).unwrap_or(true)
            {
                continue;
            }
            match sel {
                Selection::Field(f) => out.entry(f.response_key()).or_default().push(f.as_ref()),
                Selection::FragmentSpread(s) => {
                    if !visited.insert(&s.fragment_name) {
                        continue;
                    }
                    let Some(fr) = self.doc.fragments.get(&s.fragment_name) else {
                        continue;
                    };
                    if !self.applies(ty, fr.type_condition()) {
                        continue;
                    }
                    let inner: Vec<&Selection> = fr.selection_set.selections.iter().collect();
                    self.collect(ty, &inner, visited, out);
                }
                Selection::InlineFragment(i) => {
                    if let Some(c) = &i.type_condition
                        && !self.applies(ty, c)
                    {
                        continue;
                    }
                    let inner: Vec<&Selection> = i.selection_set.selections.iter().collect();
                    self.collect(ty, &inner, visited, out);
                }
            }
        }
    }

    fn applies(&self, ty: &str, cond: &str) -> bool {
        let s = &self.c.api;
        let Some(obj) = s.get_object(ty) else {
            return false;
        };
        match s.types.get(cond) {
            Some(ExtendedType::Object(_)) => cond == ty,
            Some(ExtendedType::Interface(_)) => obj.implements_interfaces.contains(cond),
            Some(ExtendedType::Union(u)) => u.members.contains(ty),
            _ => false,
        }
    }

    fn grouped<'d>(&self, ty: &str, fields: &[&'d Field]) -> IndexMap<&'d Name, Vec<&'d Field>>
    where
        'a: 'd,
    {
        let sels: Vec<&Selection> = fields
            .iter()
            .flat_map(|f| f.selection_set.selections.iter())
            .collect();
        let mut out = IndexMap::default();
        self.collect(ty, &sels, &mut AHashSet::default(), &mut out);
        out
    }

    fn add_group(&mut self, g: Group) -> Result<usize, GqlError> {
        let max = self.limits.max_groups;
        if self.plan.groups.len() >= max {
            return Err(too_complex(
                format!("the document needs more than {max} fetch groups"),
                max as u64,
                self.plan.groups.len() as u64 + 1,
                &g.path,
            ));
        }
        self.plan.groups.push(g);
        Ok(self.plan.groups.len() - 1)
    }

    fn count_nodes(&mut self, n: u64, path: &str) -> Result<(), GqlError> {
        self.plan.estimate = self.plan.estimate.saturating_add(n);
        if n > self.biggest.0 {
            self.biggest = (n, path.to_string());
        }
        let max = self.limits.max_nodes;
        if self.plan.estimate > max {
            return Err(too_complex(
                format!(
                    "the response could hold {} or more nodes, more than the limit of {max}; {} contributes the most",
                    self.plan.estimate, self.biggest.1
                ),
                max,
                self.plan.estimate,
                &self.biggest.1,
            ));
        }
        Ok(())
    }

    fn depth(&mut self, d: u32, path: &str) -> Result<(), GqlError> {
        self.plan.depth = self.plan.depth.max(d);
        let max = self.limits.max_depth;
        if d > max {
            return Err(too_complex(
                format!("{path} is at depth {d}, deeper than the limit of {max}"),
                max as u64,
                d as u64,
                path,
            )
            .with("depth", d));
        }
        Ok(())
    }

    /// `first` (or `last`) of a field: in range, or the default.
    fn page_size(
        &self,
        args: &Map<String, J>,
        k: &str,
        f: &Field,
    ) -> Result<Option<u64>, GqlError> {
        match args.get(k) {
            None | Some(J::Null) => Ok(None),
            Some(v) => {
                let n = v
                    .as_i64()
                    .ok_or_else(|| bad_input(format!("{k} must be an integer"), f, self.doc))?;
                let max = self.limits.max_first as i64;
                if n < 0 {
                    return Err(bad_input(format!("{k} must not be negative"), f, self.doc));
                }
                if n > max {
                    return Err(bad_input(
                        format!("{k} is {n}, more than the limit of {max}"),
                        f,
                        self.doc,
                    )
                    .with("limit", max));
                }
                Ok(Some(n as u64))
            }
        }
    }

    fn offset(&self, args: &Map<String, J>, f: &Field) -> Result<u64, GqlError> {
        match args.get("offset") {
            None | Some(J::Null) => Ok(0),
            Some(v) => match v.as_i64() {
                Some(n) if n >= 0 => Ok(n as u64),
                _ => Err(bad_input("offset must not be negative", f, self.doc)),
            },
        }
    }

    /// An `orderBy` list of a mapped type, with `ID_ASC` appended.
    fn order(&self, ty: &str, args: &Map<String, J>, f: &Field) -> Result<Vec<OrderKey>, GqlError> {
        let mut keys = Vec::new();
        let t = self.c.mapping.ty(ty);
        let values = t.map(crate::api::order_values).unwrap_or_default();
        let list = match args.get("orderBy") {
            None | Some(J::Null) => Vec::new(),
            Some(J::Array(a)) => a.clone(),
            Some(v) => vec![v.clone()],
        };
        let mut has_id = false;
        for v in list {
            let s = v.as_str().unwrap_or_default();
            let (stem, desc) = if let Some(x) = s.strip_suffix("_DESC") {
                (x, true)
            } else if let Some(x) = s.strip_suffix("_ASC") {
                (x, false)
            } else {
                return Err(bad_input(format!("unknown order {s}"), f, self.doc));
            };
            if stem == "ID" {
                has_id = true;
                keys.push(OrderKey { pred: None, desc });
                continue;
            }
            let field = values
                .iter()
                .find(|(v, _)| v == stem)
                .and_then(|(_, n)| t.and_then(|t| t.field(n)))
                .ok_or_else(|| bad_input(format!("unknown order {s}"), f, self.doc))?;
            keys.push(OrderKey {
                pred: Some(field.predicate.clone()),
                desc,
            });
        }
        if !has_id {
            keys.push(OrderKey {
                pred: None,
                desc: false,
            });
        }
        Ok(keys)
    }

    fn arguments(&self, f: &Field) -> Result<Map<String, J>, GqlError> {
        arguments(f, self.vars, self.charge).map_err(GqlError::from_engine)
    }

    /// Take the filter on `ty` out of a field's arguments. Its query copies its values
    /// into terms and expands its prefixed names, which is charged here as well.
    fn filter(
        &self,
        ty: &str,
        args: &mut Map<String, J>,
        f: &Field,
    ) -> Result<Option<J>, GqlError> {
        let v = match args.remove("filter") {
            None | Some(J::Null) => return Ok(None),
            Some(v) => v,
        };
        let compiled = json_size(&v) + algebra::filter_growth(&self.c.mapping, ty, &v);
        (self.charge)(2 * compiled).map_err(GqlError::from_engine)?;
        algebra::check_filter(&self.c.mapping, ty, &v).map_err(|e| e.at(location(f, self.doc)))?;
        Ok(Some(v))
    }

    fn lang(&self, field: &FieldMap, args: &Map<String, J>) -> Vec<String> {
        if !matches!(field.target, Target::Scalar(s) if s.is_text()) {
            return Vec::new();
        }
        if let Some(J::Array(a)) = args.get("lang") {
            return a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
        }
        field
            .lang
            .clone()
            .or_else(|| self.c.mapping.lang.clone())
            .unwrap_or_else(|| vec!["*".into()])
    }

    fn single_col(&mut self, g: usize, p: &NamedNode) -> usize {
        let grp = &mut self.plan.groups[g];
        match grp.singles.iter().position(|x| x == p) {
            Some(i) => i,
            None => {
                grp.singles.push(p.clone());
                grp.singles.len() - 1
            }
        }
    }

    fn value_field(
        &mut self,
        g: usize,
        p: &NamedNode,
        desc: bool,
        limit: Option<u64>,
    ) -> Result<usize, GqlError> {
        let vg = match self.plan.groups[g].values {
            Some(v) => v,
            None => {
                let path = format!("{}.values", self.plan.groups[g].path);
                let v = self.add_group(Group::new(path, Some(g), GroupKind::Values, ""))?;
                self.plan.groups[g].values = Some(v);
                v
            }
        };
        let grp = &mut self.plan.groups[vg];
        let same = |x: &ValueField| x.pred == *p && x.desc == desc;
        Ok(match grp.vfields.iter().position(same) {
            Some(i) => {
                // aliases of one field read the longest prefix that any of them needs
                let old = &mut grp.vfields[i].limit;
                *old = old.zip(limit).map(|(a, b)| a.max(b));
                i
            }
            None => {
                grp.vfields.push(ValueField {
                    pred: p.clone(),
                    desc,
                    limit,
                });
                grp.vfields.len() - 1
            }
        })
    }

    /// The object types a node of a declared type may be answered as; abstract types
    /// get membership flags in the group.
    fn concrete(&mut self, g: usize, declared: &str) -> Vec<String> {
        let m = &self.c.mapping;
        let types = m.possible_types(declared);
        let is_object = m.ty(declared).is_some_and(|t| !t.interface);
        self.plan.groups[g].concrete = is_object;
        if !is_object {
            self.plan.groups[g].flags = types.clone();
        }
        let mut out = types;
        if declared == "Node" {
            out.push("Resource".into());
        }
        out
    }

    /// Plan the selections of `fields` (merged fields of one response key) on the
    /// nodes of group `g`.
    fn plan_nodes(
        &mut self,
        g: usize,
        fields: &[&'a Field],
        depth: u32,
        mult: u64,
        at: &str,
    ) -> Result<(), GqlError> {
        let declared = self.plan.groups[g].declared.clone();
        let types = self.concrete(g, &declared);
        for ty in &types {
            for (_, fs) in self.grouped(ty, fields) {
                let f0 = fs[0];
                let name = f0.name.as_str();
                if name.starts_with("__") {
                    continue;
                }
                let k = key(f0);
                let path = format!("{at}.{}", f0.response_key());
                self.depth(depth + 1, &path)?;
                if name == "id" {
                    self.plan.groups[g]
                        .fields
                        .entry(ty.clone())
                        .or_default()
                        .insert(k, FieldPlan::Id);
                    continue;
                }
                if ty == "Resource" {
                    if name == "_types" {
                        let fno =
                            self.value_field(g, &NamedNode::new_unchecked(RDF_TYPE), false, None)?;
                        self.plan.groups[g]
                            .fields
                            .entry(ty.clone())
                            .or_default()
                            .insert(k, FieldPlan::Types { fno });
                    }
                    continue;
                }
                let mut args = self.arguments(f0)?;
                let keys = |field: &FieldMap| {
                    let fields: Vec<Key> = fs.iter().map(|f| key(f)).collect();
                    (g, fields, edge_of(field))
                };
                let m = &self.c.mapping;
                let Some(t) = m.ty(ty) else { continue };
                let Some(field) = t.field(name).cloned() else {
                    let Some(field) = m.connection_field(t, name).cloned() else {
                        continue;
                    };
                    let (group, count) = match self.children.get(&keys(&field)) {
                        Some(&planned) => planned,
                        None => {
                            // the ids of the field on the other types of the nodes
                            let others: Vec<String> = types
                                .iter()
                                .filter_map(|x| m.connection_field(m.ty(x)?, name))
                                .filter(|x| edge_of(x) != edge_of(&field))
                                .map(|x| connection_id(name, x))
                                .collect();
                            let planned = self.nested_connection(
                                g,
                                &field,
                                &others,
                                &fs,
                                &mut args,
                                depth + 1,
                                mult,
                                &path,
                            )?;
                            self.children.insert(keys(&field), planned);
                            planned
                        }
                    };
                    self.plan.groups[g]
                        .fields
                        .entry(ty.clone())
                        .or_default()
                        .insert(k, FieldPlan::Connection { group, count });
                    continue;
                };
                let plan = match &field.target {
                    Target::Object(target) => {
                        let first = if field.list {
                            self.page_size(&args, "first", f0)?
                                .unwrap_or(self.limits.default_first as u64)
                        } else {
                            u64::MAX
                        };
                        let offset = if field.list {
                            self.offset(&args, f0)?
                        } else {
                            0
                        };
                        let child = match self.children.get(&keys(&field)) {
                            Some(&(c, _)) => c,
                            None => {
                                let filter = if self.c.mapping.ty(target).is_some() {
                                    self.filter(target, &mut args, f0)?
                                        .map(|f| (target.clone(), f))
                                } else {
                                    None
                                };
                                let order = if field.list && self.c.mapping.ty(target).is_some() {
                                    self.order(target, &args, f0)?
                                } else {
                                    vec![OrderKey {
                                        pred: None,
                                        desc: false,
                                    }]
                                };
                                let c = self.add_group(Group::new(
                                    path.clone(),
                                    Some(g),
                                    GroupKind::Child {
                                        pred: field.predicate.clone(),
                                        inverse: field.inverse,
                                        filter,
                                        order,
                                        window: field.list.then(|| Window {
                                            first: Some(first),
                                            offset,
                                            ..Default::default()
                                        }),
                                        count: None,
                                    },
                                    target,
                                ))?;
                                self.children.insert(keys(&field), (c, None));
                                let n = if field.list {
                                    mult.saturating_mul(first)
                                } else {
                                    mult
                                };
                                self.count_nodes(n, &path)?;
                                self.plan_nodes(c, &fs, depth + 1, n, &path)?;
                                c
                            }
                        };
                        FieldPlan::Object {
                            group: child,
                            field: field.clone(),
                        }
                    }
                    _ if field.list => {
                        let first = self
                            .page_size(&args, "first", f0)?
                            .unwrap_or(self.limits.default_first as u64);
                        let offset = self.offset(&args, f0)?;
                        let desc = args.get("orderBy").and_then(J::as_str) == Some("DESC");
                        let lang = self.lang(&field, &args);
                        let limit =
                            crate::exec::any_lang(&lang).then(|| offset.saturating_add(first));
                        let fno = self.value_field(g, &field.predicate, desc, limit)?;
                        FieldPlan::Multi {
                            fno,
                            lang,
                            field: field.clone(),
                            first,
                            offset,
                            desc,
                        }
                    }
                    _ => {
                        let col = self.single_col(g, &field.predicate);
                        FieldPlan::Single {
                            col,
                            lang: self.lang(&field, &args),
                            field: field.clone(),
                        }
                    }
                };
                self.plan.groups[g]
                    .fields
                    .entry(ty.clone())
                    .or_default()
                    .insert(k, plan);
            }
        }
        Ok(())
    }

    /// The page of a connection that its arguments ask for. `nested` holds the hashes of
    /// the field on other types, and is `None` for a root connection.
    fn window(
        &mut self,
        f: &Field,
        args: &Map<String, J>,
        hash: &str,
        nested: Option<&[String]>,
    ) -> Result<Window, GqlError> {
        let first = self.page_size(args, "first", f)?;
        let last = self.page_size(args, "last", f)?;
        let offset = self.offset(args, f)?;
        let mut w = Window {
            first,
            last,
            offset,
            hash: hash.to_string(),
            connection: true,
            ..Default::default()
        };
        let invalid =
            |msg: String| GqlError::new(Code::CursorInvalid, msg).at(location(f, self.doc));
        let mut own = false;
        for k in ["after", "before"] {
            let Some(s) = args.get(k).and_then(J::as_str) else {
                continue;
            };
            let c: Cursor = cursor::decode(s).map_err(|e| invalid(format!("{k}: {e}")))?;
            let foreign = nested.is_some_and(|others| others.contains(&c.h));
            if c.h != hash && !foreign || foreign && own || c.h == hash && w.foreign {
                return Err(invalid(format!(
                    "{k}: the cursor belongs to another field, other arguments or another schema version"
                )));
            }
            (own, w.foreign) = (!foreign, foreign);
            if c.p.is_some() != nested.is_some() {
                return Err(invalid(format!(
                    "{k}: {}",
                    if nested.is_some() {
                        "the cursor of a nested connection names no parent node"
                    } else {
                        "the cursor of a collection names a parent node"
                    }
                )));
            }
            if w.parent.is_some() && w.parent != c.p {
                return Err(invalid(
                    "after and before are cursors of different parent nodes".into(),
                ));
            }
            w.parent = c.p;
            match self.plan.commit {
                Some(x) if x != c.c => {
                    return Err(invalid(format!(
                        "the cursors of the request name different commits ({x} and {})",
                        c.c
                    )));
                }
                _ => self.plan.commit = Some(c.c),
            }
            if k == "after" {
                w.after = Some(c.o);
            } else {
                w.before = Some(c.o);
            }
        }
        if w.first.is_none() && w.last.is_none() {
            w.first = Some(self.limits.default_first as u64);
        }
        Ok(w)
    }

    /// The parts of a connection of `ty` that the merged fields `fs` select.
    fn parts<'d>(&self, ty: &str, fs: &[&'d Field]) -> IndexMap<&'d Name, Vec<&'d Field>>
    where
        'a: 'd,
    {
        self.grouped(&format!("{ty}{}", crate::mapping::CONNECTION), fs)
    }

    /// Plan the nodes that the parts of a connection at `depth` select, `size` in all.
    fn plan_parts(
        &mut self,
        g: usize,
        ty: &str,
        parts: IndexMap<&'a Name, Vec<&'a Field>>,
        depth: u32,
        size: u64,
        path: &str,
    ) -> Result<(), GqlError> {
        for (_, cfs) in parts {
            let at = format!("{path}.{}", cfs[0].response_key());
            match cfs[0].name.as_str() {
                "nodes" => {
                    self.depth(depth + 1, &at)?;
                    self.plan_nodes(g, &cfs, depth + 1, size, &at)?;
                }
                "edges" => {
                    self.depth(depth + 1, &at)?;
                    for (_, efs) in self.grouped(&format!("{ty}Edge"), &cfs) {
                        if efs[0].name == "node" {
                            let at = format!("{at}.{}", efs[0].response_key());
                            self.depth(depth + 2, &at)?;
                            self.plan_nodes(g, &efs, depth + 2, size, &at)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Plan the connection of the list field `field` on the nodes of group `g`: its
    /// child group, and the group with the counts when the selection or the window
    /// needs them. `others` identify the field on the other types of those nodes.
    #[allow(clippy::too_many_arguments)]
    fn nested_connection(
        &mut self,
        g: usize,
        field: &FieldMap,
        others: &[String],
        fs: &[&'a Field],
        args: &mut Map<String, J>,
        depth: u32,
        mult: u64,
        path: &str,
    ) -> Result<(usize, Option<usize>), GqlError> {
        let Target::Object(target) = &field.target else {
            return Err(GqlError::new(Code::Internal, "a connection of values"));
        };
        let f0 = fs[0];
        let hash = |id: &str| cursor::field_hash(id, args, self.c.version);
        let own = hash(&connection_id(&f0.name, field));
        let others: Vec<String> = others.iter().map(|id| hash(id)).collect();
        let window = self.window(f0, args, &own, Some(&others))?;
        let order = self.order(target, args, f0)?;
        let filter = self.filter(target, args, f0)?.map(|f| (target.clone(), f));
        let parts = self.parts(target, fs);
        let count = if window.needs_count() || has_total(&parts) {
            Some(self.add_group(Group::new(
                format!("{path}.totalCount"),
                Some(g),
                GroupKind::ChildCount {
                    pred: field.predicate.clone(),
                    inverse: field.inverse,
                    filter: filter.clone(),
                },
                target,
            ))?)
        } else {
            None
        };
        let size = window.first.or(window.last).unwrap_or(0);
        let child = self.add_group(Group::new(
            path.to_string(),
            Some(g),
            GroupKind::Child {
                pred: field.predicate.clone(),
                inverse: field.inverse,
                filter,
                order,
                window: Some(window),
                count,
            },
            target,
        ))?;
        let size = mult.saturating_mul(size);
        self.count_nodes(size, path)?;
        self.plan_parts(child, target, parts, depth, size, path)?;
        Ok((child, count))
    }

    /// The root fields of an operation on the root type `ty`, by response key.
    pub(crate) fn root_fields(
        &self,
        ty: &str,
        op: &'a Operation,
    ) -> IndexMap<&'a Name, Vec<&'a Field>> {
        let sels: Vec<&'a Selection> = op.selection_set.selections.iter().collect();
        let mut grouped = IndexMap::default();
        self.collect(ty, &sels, &mut AHashSet::default(), &mut grouped);
        grouped
    }

    /// Plan a root field that answers with the node `id` when it is a member of `ty`.
    pub(crate) fn lookup(
        &mut self,
        path: &str,
        fields: &[&'a Field],
        ty: &str,
        id: Term,
    ) -> Result<(), GqlError> {
        self.depth(1, path)?;
        let g = self.add_group(Group::new(
            path.to_string(),
            None,
            GroupKind::Lookup {
                ty: ty.to_string(),
                id,
            },
            ty,
        ))?;
        self.count_nodes(1, path)?;
        self.plan_nodes(g, fields, 1, 1, path)?;
        self.plan
            .roots
            .insert(key(fields[0]), RootPlan::Lookup { group: g });
        Ok(())
    }

    /// Plan a root field that answers with the id of a deleted node.
    pub(crate) fn deleted(&mut self, field: &Field, id: String) {
        self.plan.roots.insert(key(field), RootPlan::Deleted(id));
    }

    pub(crate) fn finish(self) -> Plan {
        self.plan
    }

    /// Plan a query's root fields.
    pub fn plan(mut self, op: &'a Operation) -> Result<Plan, GqlError> {
        let grouped = self.root_fields("Query", op);
        for (rkey, fs) in grouped {
            let f0 = fs[0];
            let name = f0.name.as_str();
            if name.starts_with("__") {
                continue;
            }
            let Some(root) = self
                .c
                .mapping
                .roots
                .iter()
                .find(|r| r.name == name)
                .cloned()
            else {
                continue;
            };
            let path = rkey.to_string();
            self.depth(1, &path)?;
            let mut args = self.arguments(f0)?;
            let k = key(f0);
            let id = |s: &Planner| -> Result<Term, GqlError> {
                let v = args.get("id").and_then(J::as_str).unwrap_or_default();
                parse_id(v, &s.c.mapping.prefixes).map_err(|e| bad_input(e, f0, s.doc))
            };
            match &root.kind {
                RootKind::Lookup(ty) => {
                    let id = id(&self)?;
                    self.lookup(&path, &fs, ty, id)?;
                }
                RootKind::Node => {
                    let g = self.add_group(Group::new(
                        path.clone(),
                        None,
                        GroupKind::Node { id: id(&self)? },
                        "Node",
                    ))?;
                    self.count_nodes(1, &path)?;
                    self.plan_nodes(g, &fs, 1, 1, &path)?;
                    self.plan.roots.insert(k, RootPlan::Node { group: g });
                }
                RootKind::List(ty) => {
                    let first = self
                        .page_size(&args, "first", f0)?
                        .unwrap_or(self.limits.default_first as u64);
                    let window = Window {
                        first: Some(first),
                        offset: self.offset(&args, f0)?,
                        ..Default::default()
                    };
                    let g = self.add_group(Group::new(
                        path.clone(),
                        None,
                        GroupKind::Collection {
                            ty: ty.clone(),
                            filter: self.filter(ty, &mut args, f0)?,
                            order: self.order(ty, &args, f0)?,
                            window,
                            count: None,
                        },
                        ty,
                    ))?;
                    self.count_nodes(first, &path)?;
                    self.plan_nodes(g, &fs, 1, first, &path)?;
                    self.plan.roots.insert(k, RootPlan::List { group: g });
                }
                RootKind::Connection(ty) => {
                    let hash = cursor::field_hash(name, &args, self.c.version);
                    let window = self.window(f0, &args, &hash, None)?;
                    let order = self.order(ty, &args, f0)?;
                    let filter = self.filter(ty, &mut args, f0)?;
                    let parts = self.parts(ty, &fs);
                    let count = if window.needs_count() || has_total(&parts) {
                        Some(self.add_group(Group::new(
                            format!("{path}.totalCount"),
                            None,
                            GroupKind::Count {
                                ty: ty.clone(),
                                filter: filter.clone(),
                            },
                            ty,
                        ))?)
                    } else {
                        None
                    };
                    let size = window.first.or(window.last).unwrap_or(0);
                    let g = self.add_group(Group::new(
                        path.clone(),
                        None,
                        GroupKind::Collection {
                            ty: ty.clone(),
                            filter,
                            order,
                            window,
                            count,
                        },
                        ty,
                    ))?;
                    self.count_nodes(size, &path)?;
                    self.plan_parts(g, ty, parts, 1, size, &path)?;
                    self.plan
                        .roots
                        .insert(k, RootPlan::Connection { group: g, count });
                }
            }
        }
        Ok(self.plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every window on lists of 0 to 7 items against the slicing algorithm of the Cursor
    /// Connections specification (EdgesToReturn, after `offset`).
    #[test]
    fn spans_follow_the_connection_algorithm() {
        let opt = |n: u64| (0..=n).map(Some).chain([None]).collect::<Vec<_>>();
        for total in 0..=7u64 {
            let cursors: Vec<Option<u64>> = (1..=total).map(Some).chain([None]).collect();
            for (after, before) in cursors
                .iter()
                .flat_map(|a| cursors.iter().map(|b| (*a, *b)))
            {
                for (first, last) in opt(4)
                    .into_iter()
                    .flat_map(|f| opt(4).into_iter().map(move |l| (f, l)))
                {
                    for offset in 0..=2 {
                        if first.is_none() && last.is_none() {
                            continue;
                        }
                        let w = Window {
                            after,
                            before,
                            first,
                            last,
                            offset,
                            connection: true,
                            ..Default::default()
                        };
                        // the positions of the items the specification returns
                        let mut want: Vec<u64> = (0..total)
                            .filter(|p| *p >= after.unwrap_or(0) + offset)
                            .filter(|p| before.is_none_or(|b| *p + 1 < b))
                            .collect();
                        if let Some(f) = first {
                            want.truncate(f as usize);
                        }
                        if let Some(l) = last {
                            want.drain(..want.len().saturating_sub(l as usize));
                        }
                        let span = w.span();
                        let (skip, take) = span.slice();
                        let mut read: Vec<u64> = (0..total).collect();
                        if span.from_end {
                            read.reverse();
                        }
                        let mut read: Vec<u64> =
                            read.into_iter().skip(skip).take(take.unwrap()).collect();
                        if span.from_end {
                            read.reverse();
                        }
                        let counts = if w.needs_count() {
                            vec![Some(total)]
                        } else {
                            vec![Some(total), None]
                        };
                        for count in counts {
                            let p = span.place(read.len(), count);
                            assert_eq!(read[p.items.clone()], want, "{w:?} of {total}");
                            if let (Some(a), Some(b)) = (want.first(), want.last()) {
                                assert_eq!(p.base, *a, "{w:?} of {total}");
                                assert_eq!(p.has_prev, *a > 0, "{w:?} of {total}");
                                assert_eq!(p.has_next, *b + 1 < total, "{w:?} of {total}");
                            }
                        }
                    }
                }
            }
        }
    }
}
