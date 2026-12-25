//! `MATCH`, `OPTIONAL MATCH` and pattern predicates (spec F01 §5.2, §5.3 and §6.2).

use super::alg::{self, E, P};
use super::{
    Binding, Compiler, Ex, MAX_BRANCHES, Rel, Scope, Segment, Table, Ty, Type, find, overlay,
};
use crate::ast::*;
use crate::error::{Code, Diagnostic, Pos, Result, later, semantic};
use crate::meter::Meter;
use crate::names::{Numbers, RDF_REIFIES, Role, reifies};
use crate::value::{Const, bounded};
use oxrdf::vocab::rdf;
use oxrdf::{BlankNode, NamedNode, NamedOrBlankNode, Term, Variable};
use spargebra::algebra::{AggregateFunction, PropertyPathExpression};
use spargebra::term::{GroundTerm, TriplePattern};
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

/// The IRI of a label or type that names nothing in the view. A pattern on it matches
/// nothing.
const UNKNOWN: &str = "urn:x-sparkles:cypher:unknown";

/// A relationship's reifiers, looked up once its triple is bound.
struct Lookup {
    s: Variable,
    t: Type,
    o: Variable,
    r: Variable,
    /// the relationship must have a reifier
    required: bool,
}

/// A read of a multi-valued property: the subject, the property and the expression.
type Read = ((Variable, NamedNode), Expr);

/// The bytes of the two comparisons for a pair of reads: the nodes with each other in a
/// test of the row, and the nodes and the values in the choice.
const PAIR: usize = 8 * size_of::<E>() + 6 * 64;

/// Conditions that choose the values of the properties they read together.
#[derive(Clone)]
struct Group<'e> {
    conditions: Vec<&'e Expr>,
    /// one read of each property of each variable
    reads: Vec<Read>,
    /// the groups that this one is made of, by number
    parts: Vec<usize>,
}

impl<'e> Group<'e> {
    /// The groups with this one, merged with each that has a read that `touch` relates to
    /// one of its own. No two of `groups` have a read in common.
    fn merge(
        mut self,
        groups: Vec<Group<'e>>,
        touch: impl Fn(&(Variable, NamedNode), &(Variable, NamedNode)) -> bool,
        meter: &mut Meter,
    ) -> Result<Vec<Group<'e>>> {
        let own = self.reads.len();
        let mut apart = Vec::with_capacity(groups.len() + 1);
        for g in groups {
            let mut joined = false;
            for (a, _) in &g.reads {
                meter.tick()?;
                if self.reads[..own].iter().any(|(b, _)| touch(a, b)) {
                    joined = true;
                    break;
                }
            }
            if !joined {
                apart.push(g);
                continue;
            }
            self.conditions.extend(g.conditions);
            self.parts.extend(g.parts);
            for r in g.reads {
                if !self.reads[..own].iter().any(|(k, _)| *k == r.0) {
                    self.reads.push(r);
                }
            }
        }
        apart.push(self);
        Ok(apart)
    }
}

/// The parts of a pattern that is being built.
#[derive(Default)]
struct Sink {
    bgp: Vec<TriplePattern>,
    others: Vec<P>,
    filters: Vec<E>,
    lookups: Vec<Lookup>,
    /// nodes that so far are only the object of a triple, which may be a literal
    objects: Vec<Variable>,
}

/// A relationship of the clause, for relationship uniqueness.
struct Step {
    rel: Rel,
    /// the types it can have, or `None` for every type
    types: Option<Vec<NamedNode>>,
    /// the pattern it comes from
    pattern: usize,
}

/// A clause's pattern before it meets the rows so far.
#[derive(Default)]
struct Core {
    sink: Sink,
    steps: Vec<Step>,
    /// nodes that some triple, or the rows so far, prove to be resources
    anchored: HashSet<Variable>,
    /// nodes that a pattern binds
    touched: HashSet<Variable>,
    /// the nodes of the clause, with the labels that find them
    nodes: Vec<(Variable, Vec<NamedNode>)>,
    /// nodes of the rows so far, whose null rejects the row
    earlier: Vec<Variable>,
    /// nodes and relationships fixed by their identifiers
    pinned: HashSet<Variable>,
    /// conditions of inline property maps
    conditions: Vec<Expr>,
    /// conditions that read variables of the rows so far
    outside: Vec<E>,
    scope: Scope,
}

/// What a clause's patterns are matched for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Match,
    Optional,
    Exists,
}

fn plain(kind: Kind, pos: Pos) -> Expr {
    let mut e = Expr {
        kind,
        pos,
        depth: 1,
    };
    e.depth += e.children().iter().map(|c| c.depth).max().unwrap_or(0);
    e
}

fn overlap(a: &Option<Vec<NamedNode>>, b: &Option<Vec<NamedNode>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.iter().any(|t| b.contains(t)),
        _ => true,
    }
}

impl Compiler<'_> {
    // ---------------------------------------------------------------- clause ------

    pub(super) fn matching(
        &mut self,
        t: &mut Table,
        optional: bool,
        parts: &[Part],
        filter: Option<&Expr>,
    ) -> Result<()> {
        let mode = if optional {
            Mode::Optional
        } else {
            Mode::Match
        };
        let mut core = self.core(t, parts, mode)?;
        let mut list = std::mem::take(&mut core.conditions);
        if let Some(f) = filter {
            self.refuse_aggregate(f)?;
            list.extend(f.conjuncts().into_iter().cloned());
        }
        self.shared = self.shared_reads(t, &core, &list)?;
        let mut rest = Vec::new();
        for e in list {
            if !self.fast(t, &mut core, &e, mode)? {
                rest.push(e);
            }
        }
        self.generators(&mut core);
        let Core {
            sink,
            anchored,
            earlier,
            outside,
            scope,
            ..
        } = core;
        let nullable: Vec<Variable> = sink
            .lookups
            .iter()
            .filter(|l| !l.required)
            .map(|l| l.r.clone())
            .collect();
        if optional {
            let outer = std::mem::take(t);
            let mut right = Table {
                scope: overlay(&outer.scope, &scope),
                outer: Some(Box::new(outer)),
                ..Table::default()
            };
            self.build(&mut right, sink, &anchored);
            right.nullable.extend(nullable);
            right.flush();
            right.filters.extend(outside);
            self.conditions(&mut right, &rest)?;
            let Some(left) = right.outer.take() else {
                unreachable!("the right side keeps its left side")
            };
            *t = *left;
            // the rows so far keep a null node, which this clause cannot match
            let mut on = std::mem::take(&mut right.filters);
            for v in earlier.iter().filter(|v| t.nullable.contains(*v)) {
                on.push(E::Bound(v.clone()));
            }
            let empty = matches!(&right.pattern, P::Bgp { patterns } if patterns.is_empty());
            if !empty {
                t.left_join(right.pattern, alg::all(on));
            }
            let new: Vec<Variable> = right.bound.difference(&t.bound).cloned().collect();
            for (k, x) in right.props {
                // a property of a node bound before would outlive a failed match
                if !t.bound.contains(&k.0) {
                    t.props.push((k, Ex { some: false, ..x }));
                }
            }
            for (v, x) in right.types {
                if !t.bound.contains(&v) {
                    t.types.push((v, Ex { some: false, ..x }));
                }
            }
            t.nullable.extend(new.iter().cloned());
            t.bound.extend(new);
            t.scope = overlay(&t.scope, &scope);
        } else {
            self.build(t, sink, &anchored);
            t.nullable.extend(nullable);
            for v in &earlier {
                if t.nullable.contains(v) {
                    t.filters.push(E::Bound(v.clone()));
                }
            }
            t.filters.extend(outside);
            t.scope = overlay(&t.scope, &scope);
            self.conditions(t, &rest)?;
            t.flush();
            for v in &earlier {
                t.nullable.remove(v);
            }
        }
        t.scope.retain(|(n, _)| !n.starts_with('\0'));
        Ok(())
    }

    /// A pattern predicate: true when the pattern matches from the row.
    pub(super) fn predicate(&mut self, t: &mut Table, part: &Part, pos: Pos) -> Result<Ex> {
        if part.chain.is_empty() {
            return Err(semantic(
                pos,
                "UnexpectedSyntax",
                "a pattern in an expression needs a relationship",
            ));
        }
        let mut core = self.core(t, std::slice::from_ref(part), Mode::Exists)?;
        let list = std::mem::take(&mut core.conditions);
        let shared = self.shared_reads(t, &core, &list)?;
        let enclosing = std::mem::replace(&mut self.shared, shared);
        let mut rest = Vec::new();
        for e in list {
            if !self.fast(t, &mut core, &e, Mode::Exists)? {
                rest.push(e);
            }
        }
        self.shared = enclosing;
        self.generators(&mut core);
        let outer = std::mem::take(t);
        let mut inner = Table {
            scope: overlay(&outer.scope, &core.scope),
            outer: Some(Box::new(outer)),
            ..Table::default()
        };
        // conditions of the enclosing expression do not reach into the pattern
        let strict = std::mem::take(&mut self.strict_reads);
        let choices = std::mem::take(&mut self.choices);
        self.build(&mut inner, core.sink, &core.anchored);
        inner.filters.extend(core.outside);
        self.conditions(&mut inner, &rest)?;
        inner.flush();
        self.strict_reads = strict;
        self.choices = choices;
        if let Some(outer) = inner.outer.take() {
            *t = *outer;
        }
        Ok(Ex::new(alg::exists(inner.pattern), Ty::Bool, true))
    }

    /// Put a sink on top of a table: its triples and unions, then the reifiers, then the
    /// filters.
    fn build(&mut self, t: &mut Table, sink: Sink, anchored: &HashSet<Variable>) {
        let Sink {
            bgp,
            others,
            mut filters,
            lookups,
            objects,
        } = sink;
        // an object that is also a subject is a resource already
        let mut seen = HashSet::new();
        for v in objects {
            if !anchored.contains(&v) && seen.insert(v.clone()) {
                filters.push(alg::resource_check(&v));
            }
        }
        let mut new = alg::bgp(bgp);
        for p in others {
            new = alg::join(new, p);
        }
        t.join(new);
        for l in lookups {
            // the term is computed first, so that the reifiers join on one bound variable
            let term = self.var(&format!("{}_triple", l.r.as_str()));
            t.extend(
                &term,
                alg::triple_term(alg::var(&l.s), l.t.expr(), alg::var(&l.o)),
            );
            let read = alg::bgp(vec![alg::tp(l.r.clone(), reifies(), term)]);
            if l.required {
                t.join(read);
            } else {
                t.left_join(read, None);
                t.bound.insert(l.r);
            }
        }
        t.filters.extend(filters);
    }

    /// Bind the nodes that no triple of the clause binds, such as `(n)` alone.
    fn generators(&mut self, core: &mut Core) {
        for (v, _) in std::mem::take(&mut core.nodes) {
            if core.touched.contains(&v) || !core.touched.insert(v.clone()) {
                continue;
            }
            if core.pinned.contains(&v) {
                let (subject, object) = self.node_uses(&v);
                core.sink
                    .filters
                    .push(alg::or(alg::exists(subject), alg::exists(object)));
            } else {
                let p = self.node_set(&v);
                core.sink.others.push(p);
            }
        }
    }

    /// The triples that make a term a node: any with it as the subject, and relationships
    /// with it as the object (spec F01 §2.1).
    fn node_uses(&mut self, v: &Variable) -> (P, P) {
        let (p, o) = (self.var("p"), self.var("o"));
        let (s, q) = (self.var("s"), self.var("p"));
        (
            alg::bgp(vec![alg::tp(v.clone(), p, o)]),
            alg::filter(
                alg::bgp(vec![alg::tp(s, q.clone(), v.clone())]),
                Some(alg::and(alg::resource_check(v), relationship_type(&q))),
            ),
        )
    }

    /// Every node of the view, once.
    fn node_set(&mut self, v: &Variable) -> P {
        let (subject, object) = self.node_uses(v);
        alg::distinct(alg::project(alg::union(subject, object), vec![v.clone()]))
    }

    // -------------------------------------------------------------- patterns ------

    fn core(&mut self, t: &mut Table, parts: &[Part], mode: Mode) -> Result<Core> {
        let mut core = Core::default();
        // the types of every relationship pattern of the clause
        let mut types = Vec::new();
        for (rel, _) in parts.iter().flat_map(|p| &p.chain) {
            types.push(self.types(rel)?);
        }
        let mut index = 0;
        for part in parts {
            let mut from = self.node(t, &mut core, &part.start, mode)?;
            let mut path = vec![Segment::Node(from.clone())];
            for (rel, node) in &part.chain {
                let to = self.node(t, &mut core, node, mode)?;
                let one = Relationship {
                    pattern: rel,
                    from: &from,
                    to: &to,
                    index,
                    types: &types,
                    named: part.path.is_some(),
                };
                path.extend(self.relationship(t, &mut core, one, mode)?);
                index += 1;
                from = to;
            }
            if let Some(name) = &part.path {
                self.declare(t, &core, name, mode)?;
                core.scope.push((name.name.clone(), Binding::Path(path)));
            }
        }
        self.uniqueness(&mut core);
        Ok(core)
    }

    /// Refuse a name that is already taken, or a new name in a pattern predicate.
    fn declare(&self, t: &Table, core: &Core, name: &Var, mode: Mode) -> Result<()> {
        if mode == Mode::Exists {
            return Err(undefined(name));
        }
        if find(&core.scope, &name.name).is_some() || find(&t.scope, &name.name).is_some() {
            return Err(semantic(
                name.pos,
                "VariableAlreadyBound",
                format!("the variable '{}' is already in scope", name.name),
            ));
        }
        Ok(())
    }

    /// The variable of a node pattern, with its labels and properties added to the core.
    fn node(
        &mut self,
        t: &mut Table,
        core: &mut Core,
        n: &NodePattern,
        mode: Mode,
    ) -> Result<Variable> {
        let conflict = |name: &Var, kind: &str| {
            semantic(
                name.pos,
                "VariableTypeConflict",
                format!("the variable '{}' is {kind} and not a node", name.name),
            )
        };
        let mut name = None;
        let v = match &n.var {
            Some(x) => {
                name = Some(x.name.clone());
                if let Some(b) = find(&core.scope, &x.name) {
                    match b {
                        Binding::Node(v) => v.clone(),
                        Binding::Rel(_) => return Err(conflict(x, "a relationship")),
                        _ => return Err(conflict(x, "a path or a list")),
                    }
                } else if let Some(b) = find(&t.scope, &x.name).cloned() {
                    match b {
                        Binding::Node(v) => {
                            let k = self.key(t, &v);
                            core.anchored.insert(k.clone());
                            core.touched.insert(k.clone());
                            core.earlier.push(v);
                            k
                        }
                        Binding::Const(Const::Null) => {
                            // null is no node, so the clause matches nothing
                            core.sink.filters.push(alg::boolean(false));
                            let v = self.var(&x.name);
                            core.nodes.push((v.clone(), Vec::new()));
                            v
                        }
                        Binding::Rel(_) => return Err(conflict(x, "a relationship")),
                        Binding::Path(_) => return Err(conflict(x, "a path")),
                        _ => return Err(conflict(x, "a value")),
                    }
                } else if mode == Mode::Exists {
                    return Err(undefined(x));
                } else {
                    let v = self.var(&x.name);
                    core.nodes.push((v.clone(), Vec::new()));
                    core.scope.push((x.name.clone(), Binding::Node(v.clone())));
                    v
                }
            }
            None => {
                let v = self.var("node");
                core.nodes.push((v.clone(), Vec::new()));
                v
            }
        };
        for l in &n.labels {
            let class = self
                .resolve(Role::Label, l)?
                .unwrap_or_else(|| NamedNode::new_unchecked(UNKNOWN));
            core.label(&v, &class);
        }
        if let Some(props) = &n.props {
            let name = name.unwrap_or_else(|| {
                let h = self.hidden();
                core.scope.push((h.clone(), Binding::Node(v.clone())));
                h
            });
            core.inline(props, &name);
        }
        Ok(v)
    }

    /// The IRIs of a relationship pattern's types, or `None` for any type.
    fn types(&mut self, rel: &RelPattern) -> Result<Option<Vec<NamedNode>>> {
        if rel.types.is_empty() {
            return Ok(None);
        }
        let mut out: Vec<NamedNode> = Vec::new();
        for n in &rel.types {
            if let Some(p) = self.resolve(Role::Type, n)?
                && !out.contains(&p)
            {
                out.push(p);
            }
        }
        if out.is_empty() {
            out.push(NamedNode::new_unchecked(UNKNOWN));
        }
        Ok(Some(out))
    }

    fn relationship(
        &mut self,
        t: &mut Table,
        core: &mut Core,
        one: Relationship<'_>,
        mode: Mode,
    ) -> Result<Vec<Segment>> {
        let rel = one.pattern;
        let (from, to) = (one.from, one.to);
        core.touched.extend([from.clone(), to.clone()]);
        if rel.length.is_some() {
            return self.variable_length(t, core, one, mode);
        }
        let types = &one.types[one.index];
        // the same relationship as in an earlier clause
        let mut earlier = None;
        if let Some(name) = &rel.var {
            if let Some(b) = find(&core.scope, &name.name) {
                return Err(match b {
                    Binding::Rel(_) => semantic(
                        name.pos,
                        "RelationshipUniquenessViolation",
                        format!(
                            "the relationship '{}' occurs twice in one clause",
                            name.name
                        ),
                    ),
                    _ => rel_conflict(name),
                });
            }
            match find(&t.scope, &name.name) {
                Some(Binding::Rel(r)) => earlier = Some(r.clone()),
                Some(Binding::Const(Const::Null)) => {
                    core.sink.filters.push(alg::boolean(false));
                }
                Some(_) => return Err(rel_conflict(name)),
                None if mode == Mode::Exists => return Err(undefined(name)),
                None => {}
            }
        }
        // in a pattern predicate, how often a lone relationship matches does not show
        let lookup = self.names.facts.has_reifiers
            && (mode != Mode::Exists
                || rel.props.is_some()
                || earlier.is_some()
                || one.types.len() > 1);
        let hint = rel
            .var
            .as_ref()
            .map_or_else(|| "rel".to_string(), |v| v.name.clone());
        let reifier = lookup.then(|| self.var(&format!("{hint}_reifier")));
        let mut r = self.step(
            &mut core.sink,
            from,
            to,
            types,
            rel.direction,
            &hint,
            reifier,
            rel.props.is_some(),
        );
        match rel.direction {
            Direction::Right => {
                core.anchored.insert(from.clone());
            }
            Direction::Left => {
                core.anchored.insert(to.clone());
            }
            Direction::Both => {}
        }
        if mode == Mode::Optional
            && let Type::Const(p) = &r.t
            && t.bound.contains(&r.o)
        {
            // a variable of this match, which tells a failed match from a null
            let v = self.var(&format!("{hint}_type"));
            core.sink
                .others
                .push(alg::extend(P::default(), &v, alg::iri(p)));
            r.t = Type::Var(v);
        }
        if let Some(old) = &earlier {
            for (a, b) in [
                (alg::var(&r.s), alg::var(&old.s)),
                (r.t.expr(), old.t.expr()),
                (alg::var(&r.o), alg::var(&old.o)),
            ] {
                core.outside.push(alg::same(a, b));
            }
            if let (Some(a), Some(b)) = (&r.r, &old.r) {
                core.outside.push(E::Coalesce(vec![
                    alg::same(alg::var(a), alg::var(b)),
                    alg::and(alg::not(E::Bound(a.clone())), alg::not(E::Bound(b.clone()))),
                ]));
            }
        }
        core.steps.push(Step {
            rel: r.clone(),
            types: types.clone(),
            pattern: one.index,
        });
        let name = match &rel.var {
            Some(v) => v.name.clone(),
            None => self.hidden(),
        };
        if earlier.is_none() {
            core.scope.push((name.clone(), Binding::Rel(r.clone())));
        }
        if let Some(props) = &rel.props {
            core.inline(props, &name);
        }
        Ok(vec![Segment::Rel(r), Segment::Node(to.clone())])
    }

    /// One relationship between two nodes, in the direction of the pattern.
    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        sink: &mut Sink,
        from: &Variable,
        to: &Variable,
        types: &Option<Vec<NamedNode>>,
        direction: Direction,
        hint: &str,
        reifier: Option<Variable>,
        required: bool,
    ) -> Rel {
        let ty = match types.as_deref() {
            Some([one]) => Type::Const(one.clone()),
            list => {
                let v = self.var(&format!("{hint}_type"));
                match list {
                    Some(list) => sink.others.push(alg::values(
                        vec![v.clone()],
                        list.iter()
                            .map(|p| vec![Some(GroundTerm::NamedNode(p.clone()))])
                            .collect(),
                    )),
                    None => sink.filters.push(relationship_type(&v)),
                }
                Type::Var(v)
            }
        };
        let triple = |s: &Variable, o: &Variable| match &ty {
            Type::Const(p) => alg::tp(s.clone(), p.clone(), o.clone()),
            Type::Var(v) => alg::tp(s.clone(), v.clone(), o.clone()),
        };
        let (s, o) = match direction {
            Direction::Right => (from.clone(), to.clone()),
            Direction::Left => (to.clone(), from.clone()),
            Direction::Both => {
                let s = self.var(&format!("{hint}_start"));
                let o = self.var(&format!("{hint}_end"));
                let branch = |a: &Variable, b: &Variable, inner: P| {
                    alg::extend(alg::extend(inner, &s, alg::var(a)), &o, alg::var(b))
                };
                // a loop matches in one direction only
                let forth = branch(from, to, alg::bgp(vec![triple(from, to)]));
                let back = if from == to {
                    None
                } else {
                    Some(branch(
                        to,
                        from,
                        alg::filter(
                            alg::bgp(vec![triple(to, from)]),
                            Some(alg::not(alg::same(alg::var(from), alg::var(to)))),
                        ),
                    ))
                };
                sink.others.push(match back {
                    Some(back) => alg::union(forth, back),
                    None => forth,
                });
                sink.objects.extend([from.clone(), to.clone()]);
                (s, o)
            }
        };
        if direction != Direction::Both {
            sink.bgp.push(triple(&s, &o));
            sink.objects.push(o.clone());
        }
        if let Some(r) = &reifier {
            sink.lookups.push(Lookup {
                s: s.clone(),
                t: ty.clone(),
                o: o.clone(),
                r: r.clone(),
                required,
            });
        }
        Rel {
            s,
            t: ty,
            o,
            r: reifier,
        }
    }

    /// Relationship isomorphism: two relationships of one clause are never the same.
    fn uniqueness(&mut self, core: &mut Core) {
        let mut out = Vec::new();
        for (i, a) in core.steps.iter().enumerate() {
            for b in &core.steps[i + 1..] {
                // the steps of one variable-length pattern differ inside its branches
                if a.pattern != b.pattern && overlap(&a.types, &b.types) {
                    out.push(E::Coalesce(vec![
                        different(&a.rel, &b.rel),
                        alg::boolean(true),
                    ]));
                }
            }
        }
        // the variables of a step are unbound where its branch is shorter, so these wait
        // until the unions are joined
        core.sink.filters.extend(out);
    }

    // ------------------------------------------------------- variable length ------

    fn variable_length(
        &mut self,
        t: &mut Table,
        core: &mut Core,
        one: Relationship<'_>,
        mode: Mode,
    ) -> Result<Vec<Segment>> {
        let rel = one.pattern;
        let (from, to) = (one.from, one.to);
        let types = &one.types[one.index];
        let Some((min, max)) = rel.length else {
            return Ok(Vec::new());
        };
        let min = min.unwrap_or(1);
        if let Some(name) = &rel.var {
            if matches!(find(&t.scope, &name.name), Some(Binding::Cell(_, Ty::List))) {
                return Err(later(
                    name.pos,
                    "a bound list of relationships in a pattern",
                ));
            }
            let taken = find(&core.scope, &name.name).or_else(|| find(&t.scope, &name.name));
            if matches!(taken, Some(Binding::Node(_) | Binding::Path(_))) {
                return Err(rel_conflict(name));
            }
            self.declare(t, core, name, mode)?;
        }
        let Some(max) = max else {
            return Ok(if self.reachable(t, core, &one, min, mode)? {
                vec![Segment::Node(to.clone())]
            } else {
                self.unmatched(core, &one)
            });
        };
        let limit = u64::from(self.config.max_path_length);
        if max > limit {
            self.refuse(Diagnostic::new(
                Code::PathTooLong,
                "PathTooLong",
                format!(
                    "a path of up to {max} relationships is longer than the limit of {limit}. Lower the upper bound."
                ),
            )
            .at(rel.pos)
            .with("maxPathLength", limit));
            return Ok(self.unmatched(core, &one));
        }
        if max < min {
            core.sink.filters.push(alg::boolean(false));
        }
        self.branches = self
            .branches
            .saturating_mul((max + 1).saturating_sub(min).max(1));
        if self.branches > MAX_BRANCHES {
            self.refuse(Diagnostic::new(
                Code::PathTooLong,
                "PathTooLong",
                format!(
                    "the variable-length patterns of the query expand to more than {MAX_BRANCHES} branches. Lower their upper bounds."
                ),
            )
            .at(rel.pos));
            return Ok(self.unmatched(core, &one));
        }
        let hint = rel
            .var
            .as_ref()
            .map_or_else(|| "rel".to_string(), |v| v.name.clone());
        let props = match &rel.props {
            Some(p) => self.step_conditions(t, p)?,
            None => Vec::new(),
        };
        // other relationships of the clause that a step could coincide with
        let shared = one
            .types
            .iter()
            .enumerate()
            .any(|(i, other)| i != one.index && overlap(types, other));
        // two steps of a trail are told apart by their reifiers, also in a predicate
        let lookup = self.names.facts.has_reifiers
            && (mode != Mode::Exists || !props.is_empty() || one.types.len() > 1 || max > 1);
        let list = rel.var.as_ref().map(|v| self.var(&v.name));
        let steps = one.named.then(|| self.var(&format!("{hint}_steps")));
        let count = usize::try_from(max).unwrap_or(0);
        // the variables of each step, the same in every branch
        let reifiers: Vec<Option<Variable>> = (0..count)
            .map(|_| lookup.then(|| self.var(&format!("{hint}_reifier"))))
            .collect();
        let shares: Vec<Rel> = if shared {
            (0..count)
                .map(|i| Rel {
                    s: self.var(&format!("{hint}_start")),
                    t: Type::Var(self.var(&format!("{hint}_type"))),
                    o: self.var(&format!("{hint}_end")),
                    r: reifiers[i].clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut union: Option<P> = None;
        for length in min..=max {
            let length = usize::try_from(length).unwrap_or(0);
            let mut branch = Table::default();
            let mut rels: Vec<Rel> = Vec::new();
            let mut nodes: Vec<Variable> = Vec::new();
            if length == 0 {
                let start = self.zero_length(core, from, to);
                branch.join(start);
            } else {
                let mut sink = Sink::default();
                let mut at = from.clone();
                for (i, reifier) in reifiers.iter().enumerate().take(length) {
                    let next = if i + 1 == length {
                        to.clone()
                    } else {
                        self.var("node")
                    };
                    rels.push(self.step(
                        &mut sink,
                        &at,
                        &next,
                        types,
                        rel.direction,
                        &hint,
                        reifier.clone(),
                        !props.is_empty(),
                    ));
                    nodes.push(next.clone());
                    at = next;
                }
                let mut anchored = core.anchored.clone();
                match rel.direction {
                    Direction::Right => {
                        anchored.insert(from.clone());
                        anchored.extend(nodes[..length - 1].iter().cloned());
                    }
                    Direction::Left => anchored.extend(nodes.iter().cloned()),
                    Direction::Both => {}
                }
                for (i, a) in rels.iter().enumerate() {
                    for b in &rels[i + 1..] {
                        sink.filters.push(different(a, b));
                    }
                }
                // without reifiers in the view, no relationship has a property
                if !props.is_empty() && !lookup {
                    sink.filters.push(alg::boolean(false));
                }
                self.build(&mut branch, sink, &anchored);
                for r in &rels {
                    if let Some(r) = &r.r {
                        for (key, value) in &props {
                            let c = self.has_value(r, key.as_ref(), value)?;
                            branch.filters.push(c);
                        }
                    }
                }
                branch.flush();
                for (share, r) in shares.iter().zip(&rels) {
                    branch.extend(&share.s, alg::var(&r.s));
                    branch.extend(&share.o, alg::var(&r.o));
                    if let Type::Var(v) = &share.t {
                        branch.extend(v, r.t.expr());
                    }
                }
            }
            if let Some(v) = &list {
                branch.extend(
                    v,
                    alg::spk("cypherList", rels.iter().map(Rel::identity).collect()),
                );
            }
            if let Some(v) = &steps {
                let items = rels
                    .iter()
                    .zip(&nodes)
                    .flat_map(|(r, n)| [r.identity(), alg::var(n)])
                    .collect();
                branch.extend(v, alg::spk("cypherList", items));
            }
            union = Some(match union.take() {
                None => branch.pattern,
                Some(u) => alg::union(u, branch.pattern),
            });
        }
        if let Some(u) = union {
            core.sink.others.push(u);
        }
        for share in shares {
            core.steps.push(Step {
                rel: share,
                types: types.clone(),
                pattern: one.index,
            });
        }
        if let (Some(name), Some(v)) = (&rel.var, list) {
            core.scope
                .push((name.name.clone(), Binding::Cell(v, Ty::List)));
        }
        Ok(match steps {
            Some(v) => vec![Segment::Steps(v)],
            None => vec![Segment::Node(to.clone())],
        })
    }

    /// Remember why the query cannot run. The rest of it is still compiled, so that a
    /// mistake in it, such as a name used for two things, is reported first.
    fn refuse(&mut self, d: Diagnostic) {
        self.refused.get_or_insert(d);
    }

    /// The names of a variable-length pattern that is refused, for the checks of the rest
    /// of the query. Nothing binds their variables, since the query does not run.
    fn unmatched(&mut self, core: &mut Core, one: &Relationship<'_>) -> Vec<Segment> {
        if let Some(name) = &one.pattern.var {
            let v = self.var(&name.name);
            core.scope
                .push((name.name.clone(), Binding::Cell(v, Ty::List)));
        }
        if one.named {
            vec![Segment::Steps(self.var("steps"))]
        } else {
            vec![Segment::Node(one.to.clone())]
        }
    }

    /// The branch of length zero: both ends are one node.
    fn zero_length(&mut self, core: &Core, from: &Variable, to: &Variable) -> P {
        let labelled = |v: &Variable| {
            core.nodes
                .iter()
                .find(|(n, labels)| n == v && !labels.is_empty())
                .map(|(_, labels)| labels.clone())
        };
        let start = match labelled(from).or_else(|| labelled(to)) {
            // the label of either end finds the node
            Some(labels) => alg::bgp(labels.iter().map(|c| alg::typed(from, c)).collect()),
            None => self.node_set(from),
        };
        if from == to {
            start
        } else {
            alg::extend(start, to, alg::var(from))
        }
    }

    /// The constant conditions on every relationship of a variable-length pattern.
    fn step_conditions(
        &mut self,
        t: &Table,
        props: &Expr,
    ) -> Result<Vec<(Option<NamedNode>, Const)>> {
        let mut out = Vec::new();
        for (key, value) in entries(props) {
            let Some(c) = self.constant(t, value)? else {
                return Err(later(
                    value.pos,
                    "a variable-length relationship with a computed property",
                ));
            };
            out.push((self.resolve(Role::Key, key)?, c));
        }
        Ok(out)
    }

    /// Whether some value of a property equals a constant.
    fn has_value(
        &mut self,
        subject: &Variable,
        key: Option<&NamedNode>,
        value: &Const,
    ) -> Result<E> {
        self.embed_constant(value)?;
        let (Some(key), Some(literal)) = (key, value.literal()) else {
            return Ok(alg::boolean(false));
        };
        let v = self.var("value");
        let mut test = alg::equal(alg::var(&v), E::Literal(literal));
        test = alg::and(alg::literal_check(&v), test);
        if let Some(tier) = self.tier(subject, key, &v) {
            test = alg::and(tier, test);
        }
        Ok(alg::exists(alg::filter(
            alg::bgp(vec![alg::tp(subject.clone(), key.clone(), v)]),
            Some(test),
        )))
    }

    /// An unbounded pattern as a property path (spec F01 §5.3). Returns false when no
    /// property path has the answer, which refuses the query.
    fn reachable(
        &mut self,
        t: &Table,
        core: &mut Core,
        one: &Relationship<'_>,
        min: u64,
        mode: Mode,
    ) -> Result<bool> {
        let rel = one.pattern;
        let (from, to) = (one.from, one.to);
        let types = &one.types[one.index];
        let shared = one
            .types
            .iter()
            .enumerate()
            .any(|(i, other)| i != one.index && overlap(types, other));
        let once = mode != Mode::Exists && !self.dedup;
        let why = if rel.direction == Direction::Both {
            Some("needs a direction")
        } else if min > 1 {
            Some("cannot start above length 1")
        } else if rel.var.is_some() || one.named {
            Some("cannot bind a variable or a path")
        } else if rel.props.is_some() {
            Some("cannot have properties")
        } else if shared {
            Some("cannot share a relationship type with another pattern of its clause")
        } else if once && self.config.strict {
            Some(
                "gives one row for each pair of nodes and not for each path, which strict=true refuses",
            )
        } else {
            None
        };
        if let Some(why) = why {
            let limit = self.config.max_path_length;
            self.refuse(
                Diagnostic::new(
                    Code::UnboundedPath,
                    "UnboundedPath",
                    format!(
                        "an unbounded variable-length pattern {why}. Give it an upper bound, such as *1..{limit}."
                    ),
                )
                .at(rel.pos),
            );
            return Ok(false);
        }
        if once {
            self.note(
                "path-multiplicity",
                "INFORMATION",
                "An unbounded variable-length pattern returns each reachable node once, where openCypher returns one row for each path.".into(),
                rel.pos,
            );
        }
        let step = match types {
            Some(list) => list
                .iter()
                .cloned()
                .map(PropertyPathExpression::NamedNode)
                .reduce(|a, b| PropertyPathExpression::Alternative(Box::new(a), Box::new(b)))
                .unwrap_or_else(|| PropertyPathExpression::NegatedPropertySet(Vec::new())),
            None => {
                PropertyPathExpression::NegatedPropertySet(vec![rdf::TYPE.into_owned(), reifies()])
            }
        };
        let (s, o) = if rel.direction == Direction::Left {
            (to, from)
        } else {
            (from, to)
        };
        let path = if min == 0 {
            PropertyPathExpression::ZeroOrMore(Box::new(step))
        } else {
            PropertyPathExpression::OneOrMore(Box::new(step))
        };
        if min == 0 {
            // a path of length zero relates every term to itself, and only nodes count
            let bound = |v: &Variable| {
                core.anchored.contains(v)
                    || t.bound.contains(v)
                    || core.nodes.iter().any(|(n, l)| n == v && !l.is_empty())
            };
            if !bound(s) && !bound(o) {
                let nodes = self.node_set(s);
                core.sink.others.push(nodes);
            }
        } else {
            core.anchored.insert(s.clone());
        }
        core.sink.objects.push(o.clone());
        core.sink.others.push(P::Path {
            subject: s.clone().into(),
            path,
            object: o.clone().into(),
        });
        Ok(true)
    }

    // ------------------------------------------------------------ conditions ------

    /// Turn a condition into a triple pattern or a seed where term matching has the same
    /// answer. Returns false when the condition must still be tested.
    fn fast(&mut self, t: &mut Table, core: &mut Core, e: &Expr, mode: Mode) -> Result<bool> {
        match &e.kind {
            Kind::HasLabels(base, labels) => {
                let Some(v) = self.own_node(core, base) else {
                    return Ok(false);
                };
                for l in labels {
                    let class = self
                        .resolve(Role::Label, l)?
                        .unwrap_or_else(|| NamedNode::new_unchecked(UNKNOWN));
                    core.label(&v, &class);
                }
                Ok(true)
            }
            Kind::Binary(Op::Eq, a, b) => {
                for (a, b) in [(a, b), (b, a)] {
                    if self.fast_equal(t, core, a, b, mode)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Kind::Binary(Op::In, a, list) => {
                let Some(base) = identifier(a) else {
                    return Ok(false);
                };
                let (Some(v), Some(Const::List(items))) =
                    (self.own_node(core, base), self.constant(t, list)?)
                else {
                    return Ok(false);
                };
                self.meter.rows(items.len())?;
                let mut iris: Vec<NamedNode> = Vec::new();
                let mut seen: HashSet<Arc<str>> = HashSet::new();
                for i in &*items {
                    match i {
                        Const::Str(s) if !s.starts_with("_:") => {
                            // the IRI, its row, and its place in the three tables
                            self.embed(i.scalar_weight() + 256)?;
                            if seen.insert(s.clone())
                                && let Ok(n) = NamedNode::new(&**s)
                            {
                                iris.push(n);
                            }
                        }
                        // a blank node needs the general comparison
                        Const::Str(_) => return Ok(false),
                        _ => {}
                    }
                }
                core.pinned.insert(v.clone());
                core.sink.others.push(alg::values(
                    vec![v],
                    iris.into_iter()
                        .map(|n| vec![Some(GroundTerm::NamedNode(n))])
                        .collect(),
                ));
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// The multi-valued properties that more than one of the conditions reads, or that
    /// they read through two variables, which can hold one node. One choice of the value
    /// must satisfy all of them (spec F01 §4.4), so a condition on such a property is
    /// still tested with the others after it has narrowed the pattern.
    fn shared_reads(
        &mut self,
        t: &Table,
        core: &Core,
        list: &[Expr],
    ) -> Result<HashSet<(Variable, NamedNode)>> {
        let mut seen = HashSet::new();
        let mut shared = HashSet::new();
        // the properties that a relationship's reifier, which can be a node too, reads
        let mut reified: HashSet<NamedNode> = HashSet::new();
        for e in list {
            let mut reads = Vec::new();
            let mut others = Vec::new();
            e.walk(&mut |x| {
                if let Kind::Prop(base, key) = &x.kind {
                    if let Some(v) = self.node_of(t, core, base) {
                        reads.push((v, key));
                    } else if let Kind::Var(name) = &base.kind
                        && let Some(Binding::Rel(_)) =
                            find(&core.scope, name).or_else(|| find(&t.scope, name))
                    {
                        others.push(key);
                    }
                }
            });
            for key in others {
                reified.extend(self.resolve(Role::Key, key)?);
            }
            let mut own = HashSet::new();
            for (v, key) in reads {
                if let Some(p) = self.resolve(Role::Key, key)?
                    && !self.names.facts.single_valued(&p)
                {
                    own.insert((v, p));
                }
            }
            for read in own {
                if !seen.insert(read.clone()) {
                    shared.insert(read);
                }
            }
        }
        let mut readers: HashMap<NamedNode, usize> = HashMap::new();
        for (_, p) in &seen {
            *readers.entry(p.clone()).or_default() += 1;
        }
        shared.extend(
            seen.into_iter()
                .filter(|(_, p)| reified.contains(p) || readers.get(p).is_some_and(|n| *n > 1)),
        );
        Ok(shared)
    }

    /// The variable of a node that an expression names: a node in scope, or the end of a
    /// relationship in scope.
    fn node_of(&self, t: &Table, core: &Core, e: &Expr) -> Option<Variable> {
        let named = |e: &Expr| match &e.kind {
            Kind::Var(name) => find(&core.scope, name)
                .or_else(|| find(&t.scope, name))
                .cloned(),
            _ => None,
        };
        match &e.kind {
            Kind::Call { name, args, .. } => match (name.as_str(), args.as_slice()) {
                ("startnode", [r]) => match named(r)? {
                    Binding::Rel(r) => Some(r.s),
                    _ => None,
                },
                ("endnode", [r]) => match named(r)? {
                    Binding::Rel(r) => Some(r.o),
                    _ => None,
                },
                _ => None,
            },
            _ => match named(e)? {
                Binding::Node(v) => Some(v),
                _ => None,
            },
        }
    }

    /// The variable of a node that this clause binds.
    fn own_node(&self, core: &Core, e: &Expr) -> Option<Variable> {
        let Kind::Var(name) = &e.kind else {
            return None;
        };
        match find(&core.scope, name) {
            Some(Binding::Node(v)) => Some(v.clone()),
            _ => None,
        }
    }

    fn fast_equal(
        &mut self,
        t: &mut Table,
        core: &mut Core,
        a: &Expr,
        b: &Expr,
        mode: Mode,
    ) -> Result<bool> {
        if let Some(base) = identifier(a) {
            let Some(c) = self.constant(t, b)? else {
                return Ok(false);
            };
            return self.pin(core, base, &c);
        }
        let Kind::Prop(base, key) = &a.kind else {
            return Ok(false);
        };
        let Some(v) = self.own_node(core, base) else {
            return Ok(false);
        };
        let Some(p) = self.resolve(Role::Key, key)? else {
            // An unknown property is null, which equals nothing. The condition is still
            // compiled, which reports what is wrong with its other side.
            core.sink.filters.push(alg::boolean(false));
            return Ok(false);
        };
        let alone = !self.shared.contains(&(v.clone(), p.clone()));
        // with a language preference, only some values of the property count
        let exact = self.config.languages.is_empty() || self.names.facts.single_valued(&p);
        if let Some(c) = self.constant(t, b)? {
            return Ok(match c {
                Const::Null | Const::Map(_) => {
                    core.sink.filters.push(alg::boolean(false));
                    true
                }
                Const::Str(_) if exact => {
                    self.embed_constant(&c)?;
                    if let Some(l) = c.literal() {
                        core.sink.bgp.push(alg::tp(v.clone(), p, l));
                        core.anchored.insert(v.clone());
                        core.touched.insert(v);
                    }
                    alone
                }
                _ => false,
            });
        }
        // A value of the rows so far. The condition is tested again after the join, so a
        // value that would differ then is left to that test alone.
        let mut earlier = !b.aggregates() && !b.volatile();
        b.walk(&mut |x| {
            earlier &= match &x.kind {
                Kind::Var(n) => find(&core.scope, n).is_none() && find(&t.scope, n).is_some(),
                Kind::Pattern(_) | Kind::Projection(..) => false,
                _ => true,
            }
        });
        if !earlier || mode == Mode::Exists {
            return Ok(false);
        }
        // any value of a property with several can satisfy the condition, and a join would
        // meet the least alone
        let mut several = Vec::new();
        self.multi_reads(t, b, &mut several)?;
        if !several.is_empty() {
            return Ok(false);
        }
        let x = self.expr(t, b)?;
        if matches!(x.ty, Ty::Node | Ty::Rel | Ty::List) {
            return Ok(false);
        }
        if let (E::Variable(c), Ty::Plain, true, true) = (&x.e, x.ty, x.some, exact) {
            core.sink.bgp.push(alg::tp(v.clone(), p, c.clone()));
            core.anchored.insert(v.clone());
            core.touched.insert(v);
            return Ok(alone);
        }
        // equal values share a key, so the rows join on it before `=` is tested
        let numbers = if x.ty.is_string() || x.ty == Ty::Bool {
            Numbers::default()
        } else {
            self.names.facts.numbers(self.reader, &p)?
        };
        let coarse = numbers.floats;
        let nths = match (coarse, numbers.wide && x.ty != Ty::Int) {
            (true, _) => 0..3,
            (false, true) => 0..2,
            (false, false) => 0..1,
        };
        let key = |e: E, nth: i64| {
            let mut args = vec![e];
            if coarse || nth > 0 {
                args.extend([alg::boolean(coarse), alg::integer(nth)]);
            }
            alg::spk("cypherKey", args)
        };
        let k = self.var("join");
        t.extend(
            &k,
            E::Coalesce(vec![
                key(x.e, 0),
                E::NamedNode(NamedNode::new_unchecked(alg::NULL_NODE)),
            ]),
        );
        let o = self.var("value");
        let read = alg::filter(
            alg::bgp(vec![alg::tp(v.clone(), p, o.clone())]),
            Some(alg::literal_check(&o)),
        );
        // a stored number has every key that a number equal to it can have, of which one
        // row meets one at most
        let keyed = nths
            .map(|nth| {
                alg::filter(
                    alg::extend(read.clone(), &k, key(alg::var(&o), nth)),
                    Some(E::Bound(k.clone())),
                )
            })
            .reduce(alg::union)
            .unwrap_or_default();
        core.sink
            .others
            .push(alg::distinct(alg::project(keyed, vec![v.clone(), k])));
        core.anchored.insert(v.clone());
        core.touched.insert(v);
        Ok(false)
    }

    /// Bind a node or a relationship of the clause to a constant identifier.
    fn pin(&mut self, core: &mut Core, base: &Expr, c: &Const) -> Result<bool> {
        let Kind::Var(name) = &base.kind else {
            return Ok(false);
        };
        let text = match c {
            Const::Str(s) => &**s,
            // no identifier is of another type
            _ => "",
        };
        match find(&core.scope, name).cloned() {
            Some(Binding::Node(v)) => {
                let term = match text.strip_prefix("_:") {
                    Some(label) => BlankNode::new(label).ok().map(Term::BlankNode),
                    None => NamedNode::new(text).ok().map(Term::NamedNode),
                };
                match term {
                    Some(term) => self.seed(core, &v, term),
                    None => core.sink.filters.push(alg::boolean(false)),
                }
                Ok(true)
            }
            Some(Binding::Rel(r)) => {
                let Some((reifier, triple)) = relationship_id(text) else {
                    core.sink.filters.push(alg::boolean(false));
                    return Ok(true);
                };
                self.seed(core, &r.s, triple.subject.into());
                self.seed(core, &r.o, triple.object);
                core.sink
                    .filters
                    .push(alg::same(r.t.expr(), alg::iri(&triple.predicate)));
                match (reifier, &r.r) {
                    (Some(x), Some(v)) => {
                        self.seed(core, v, x.into());
                        for l in core.sink.lookups.iter_mut().filter(|l| l.r == *v) {
                            l.required = true;
                        }
                    }
                    (Some(_), None) => core.sink.filters.push(alg::boolean(false)),
                    // the bare form names a relationship without a reifier
                    (None, Some(v)) => core.sink.filters.push(alg::not(E::Bound(v.clone()))),
                    (None, None) => {}
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Join a variable with one constant resource.
    fn seed(&mut self, core: &mut Core, v: &Variable, term: Term) {
        core.pinned.insert(v.clone());
        core.sink.others.push(match term {
            Term::NamedNode(n) => {
                alg::values(vec![v.clone()], vec![vec![Some(GroundTerm::NamedNode(n))]])
            }
            term => {
                // `VALUES` cannot name a stored blank node, and an initial binding can
                let s = self.var("seed");
                self.seeds.push((s.as_str().to_string(), term));
                alg::extend(P::default(), v, alg::var(&s))
            }
        });
    }

    /// Whether a value of a multi-valued property counts under the language preference:
    /// it has the first listed language that any value has (spec F01 §4.4).
    pub(super) fn tier(&mut self, s: &Variable, p: &NamedNode, v: &Variable) -> Option<E> {
        if self.config.languages.is_empty() || self.names.facts.single_valued(p) {
            return None;
        }
        let matches = |v: &Variable, tag: &str| {
            alg::holds(alg::call(
                spargebra::algebra::Function::LangMatches,
                vec![
                    alg::call(spargebra::algebra::Function::Lang, vec![alg::var(v)]),
                    alg::string(tag),
                ],
            ))
        };
        let mut out: Option<E> = None;
        let mut none_before: Option<E> = None;
        for tag in self.config.languages.clone() {
            let here = matches(v, &tag);
            let here = match &none_before {
                Some(n) => alg::and(here, n.clone()),
                None => here,
            };
            out = Some(match out.take() {
                Some(o) => alg::or(o, here),
                None => here,
            });
            let w = self.var("other");
            let none = alg::not(alg::exists(alg::filter(
                alg::bgp(vec![alg::tp(s.clone(), p.clone(), w.clone())]),
                Some(matches(&w, &tag)),
            )));
            none_before = Some(match none_before.take() {
                Some(n) => alg::and(n, none),
                None => none,
            });
        }
        match (out, none_before) {
            (Some(o), Some(n)) => Some(alg::or(o, n)),
            _ => None,
        }
    }

    /// Add conditions to the filters of a table. A condition on a multi-valued property
    /// holds when some choice of its values makes it true (spec F01 §4.4).
    pub(super) fn conditions(&mut self, t: &mut Table, list: &[Expr]) -> Result<()> {
        let mut groups: Vec<Group<'_>> = Vec::new();
        for e in list {
            let mut reads = Vec::new();
            self.multi_reads(t, e, &mut reads)?;
            if reads.is_empty() {
                let c = self.condition(t, e)?;
                t.filters.push(c);
                continue;
            }
            // conditions on one property of one variable choose its value together
            let group = Group {
                conditions: vec![e],
                reads,
                parts: Vec::new(),
            };
            groups = group.merge(groups, |a, b| a == b, &mut self.meter)?;
        }
        // Two variables can hold one node, as the ends of a path of length zero do, and
        // then their conditions choose its value together too.
        let mut wide: Vec<Group<'_>> = Vec::new();
        for (i, g) in groups.iter().enumerate() {
            let one = Group {
                parts: vec![i],
                ..g.clone()
            };
            wide = one.merge(wide, |a, b| a.1 == b.1, &mut self.meter)?;
        }
        for g in &wide {
            let mut alone = Vec::with_capacity(g.parts.len());
            for i in &g.parts {
                alone.push(self.choice(t, &groups[*i])?);
            }
            if alone.len() < 2 {
                t.filters.extend(alone);
                continue;
            }
            let mut nodes = Vec::with_capacity(g.reads.len());
            for ((subject, _), _) in &g.reads {
                nodes.push(self.key(t, subject));
            }
            let mut one_node = Vec::new();
            for (i, j) in self.pairs(&g.reads)? {
                self.meter.tick()?;
                one_node.push(alg::same(alg::var(&nodes[i]), alg::var(&nodes[j])));
            }
            let Some(one_node) = alg::balanced(one_node, alg::or, &mut self.meter)?.map(alg::holds)
            else {
                t.filters.extend(alone);
                continue;
            };
            let together = self.choice(t, g)?;
            let apart = if g.conditions.iter().any(|e| e.volatile()) {
                // each row evaluates `rand()` in one of the two tests, never in both
                alg::balanced(alone, alg::and, &mut self.meter)?
            } else {
                // Conditions that hold together hold apart, so the tests of single
                // variables stand by themselves, where the planner can move each to the
                // pattern that binds its variable.
                t.filters.extend(alone);
                None
            };
            t.filters.push(alg::iff(
                one_node,
                together,
                apart.unwrap_or_else(|| alg::boolean(true)),
            ));
        }
        Ok(())
    }

    /// The pairs of reads of one property through two variables. Their number can grow
    /// with the square of the reads, so the comparisons of each are admitted here, before
    /// they are built.
    fn pairs(&mut self, reads: &[Read]) -> Result<Vec<(usize, usize)>> {
        let mut out = Vec::new();
        for (i, ((a, p), _)) in reads.iter().enumerate() {
            for (j, ((b, q), _)) in reads.iter().enumerate().skip(i + 1) {
                self.meter.tick()?;
                if p == q && a != b {
                    bounded((out.len() as u64 + 1).saturating_mul(PAIR as u64))?;
                    self.embed(PAIR as u64)?;
                    out.push((i, j));
                }
            }
        }
        Ok(out)
    }

    /// Whether one choice of the values that a group reads makes its conditions true.
    fn choice(&mut self, t: &mut Table, g: &Group<'_>) -> Result<E> {
        let mut p = P::default();
        let mut choices: Vec<((Variable, NamedNode), Variable)> = Vec::new();
        let mut nodes: Vec<Variable> = Vec::new();
        let mut strict = Vec::new();
        for e in &g.conditions {
            rejecting_reads(e, &mut strict);
        }
        for ((subject, key), read) in &g.reads {
            let on = self.key(t, subject);
            nodes.push(on.clone());
            let v = self.var(crate::names::local_name(key.as_str()));
            let mut test = alg::literal_check(&v);
            if let Some(tier) = self.tier(&on, key, &v) {
                test = alg::and(test, tier);
            }
            let value = alg::filter(
                alg::bgp(vec![alg::tp(on, key.clone(), v.clone())]),
                Some(test),
            );
            p = if strict.contains(&read) {
                alg::join(p, value)
            } else {
                alg::left_join(p, value, None)
            };
            choices.push(((subject.clone(), key.clone()), v));
        }
        // two variables that hold one node choose the same value
        let mut tests = Vec::new();
        for (i, j) in self.pairs(&g.reads)? {
            self.meter.tick()?;
            let same = |a: &Variable, b: &Variable| alg::same(alg::var(a), alg::var(b));
            tests.push(E::Coalesce(vec![
                alg::or(
                    alg::not(same(&nodes[i], &nodes[j])),
                    same(&choices[i].1, &choices[j].1),
                ),
                alg::boolean(true),
            ]));
        }
        let before = self.choices.len();
        self.choices.extend(choices);
        for e in &g.conditions {
            tests.push(self.condition(t, e)?);
        }
        self.choices.truncate(before);
        let test = alg::balanced(tests, alg::and, &mut self.meter)?;
        Ok(alg::exists(alg::filter(p, test)))
    }

    /// The reads of multi-valued properties in a condition.
    fn multi_reads(
        &mut self,
        t: &mut Table,
        e: &Expr,
        out: &mut Vec<((Variable, NamedNode), Expr)>,
    ) -> Result<()> {
        if t.subst.iter().any(|(x, _)| x == e) {
            return Ok(());
        }
        if let Kind::Prop(base, key) = &e.kind {
            if self.constant(t, base)?.is_none()
                && let Some(owner) = self.entity(t, base)?
                && let Some(subject) = owner.subject()
                && let Some(p) = self.resolve(Role::Key, key)?
                && !self.names.facts.single_valued(&p)
            {
                let k = (subject.clone(), p);
                if !out.iter().any(|(l, _)| *l == k) {
                    out.push((k, e.clone()));
                }
            }
            return Ok(());
        }
        for c in e.children() {
            self.multi_reads(t, c, out)?;
        }
        Ok(())
    }

    /// One condition, whose null and false both drop the row.
    fn condition(&mut self, t: &mut Table, e: &Expr) -> Result<E> {
        let mut strict = Vec::new();
        rejecting_reads(e, &mut strict);
        self.strict_reads = strict.into_iter().cloned().collect();
        let x = match &e.kind {
            // Where null and false are alike, SPARQL's `=` is Cypher's, except for lists,
            // nodes and relationships. A literal of the data is none of them.
            Kind::Binary(Op::Eq, a, b) => {
                let (a, b) = (self.expr(t, a)?, self.expr(t, b)?);
                let own = |t: Ty| matches!(t, Ty::Node | Ty::Rel | Ty::List);
                if own(a.ty) || own(b.ty) || a.ty.may_be_list() && b.ty.may_be_list() {
                    self.equality(a, b)
                } else {
                    Ex::new(alg::equal(a.e, b.e), Ty::Bool, false)
                }
            }
            _ => self.expr(t, e)?,
        };
        self.strict_reads.clear();
        self.boolean(x, e.pos)
    }

    /// Read a property of a node or a reifier into a variable.
    pub(super) fn property(
        &mut self,
        t: &mut Table,
        subject: &Variable,
        p: &NamedNode,
        e: &Expr,
    ) -> Result<Ex> {
        let wanted = (subject.clone(), p.clone());
        if let Some((_, v)) = self.choices.iter().find(|(k, _)| *k == wanted) {
            return Ok(Ex::new(alg::var(v), Ty::Stored, false));
        }
        if let Some((_, x)) = t.home(subject).props.iter().find(|(k, _)| *k == wanted) {
            return Ok(x.clone());
        }
        let direct = t.outer.is_none() || t.bound.contains(subject);
        let required = direct && self.strict_reads.contains(e);
        let on = self.key(t, subject);
        let single = self.names.facts.single_valued(p);
        let v = self.var(&format!(
            "{}_{}",
            subject.as_str(),
            crate::names::local_name(p.as_str())
        ));
        if single {
            let home = t.home(subject);
            let read = alg::filter(
                alg::bgp(vec![alg::tp(on, p.clone(), v.clone())]),
                Some(alg::literal_check(&v)),
            );
            if required {
                home.join(read);
            } else {
                home.left_join(read, None);
                home.bound.insert(v.clone());
                home.nullable.insert(v.clone());
            }
            let x = Ex::new(alg::var(&v), Ty::Stored, required);
            home.props.push((wanted, x.clone()));
            return Ok(x);
        }
        // the least value and how many there were, for each subject
        let item = self.var("value");
        let count = self.var(&format!("{}_count", v.as_str()));
        let mut test = alg::literal_check(&item);
        if let Some(tier) = self.tier(&on, p, &item) {
            test = alg::and(test, tier);
        }
        let group = P::Group {
            inner: Box::new(alg::filter(
                alg::bgp(vec![alg::tp(on.clone(), p.clone(), item.clone())]),
                Some(test),
            )),
            variables: vec![on.clone()],
            aggregates: vec![
                (
                    v.clone(),
                    alg::aggregate(AggregateFunction::Min, alg::var(&item), false),
                ),
                (
                    count.clone(),
                    alg::aggregate(AggregateFunction::Count, alg::var(&item), false),
                ),
            ],
        };
        // the check below repeats the pattern so far with the constants in it
        self.meter.add(self.embedded)?;
        let home = t.home(subject);
        home.flush();
        home.left_join(
            alg::project(group, vec![on.clone(), v.clone(), count.clone()]),
            None,
        );
        home.bound.extend([v.clone(), count.clone()]);
        home.nullable.insert(v.clone());
        let x = Ex::new(alg::var(&v), Ty::Stored, false);
        home.props.push((wanted, x.clone()));
        let several = P::Slice {
            inner: Box::new(alg::project(
                alg::filter(
                    home.pattern.clone(),
                    Some(E::Greater(
                        Box::new(alg::var(&count)),
                        Box::new(alg::integer(1)),
                    )),
                ),
                vec![on],
            )),
            start: 0,
            length: Some(1),
        };
        let text = match &e.kind {
            Kind::Prop(base, key) => super::owner_text(base, key),
            _ => "the property".into(),
        };
        self.checks.push(super::Check {
            query: super::select(several),
            key: p.clone(),
            pos: e.pos,
            text,
        });
        Ok(x)
    }
}

struct Relationship<'a> {
    pattern: &'a RelPattern,
    from: &'a Variable,
    to: &'a Variable,
    index: usize,
    /// the types of every relationship pattern of the clause
    types: &'a [Option<Vec<NamedNode>>],
    /// the part has a path variable
    named: bool,
}

/// The entries of the property map of a pattern.
fn entries(props: &Expr) -> &[(Name, Expr)] {
    match &props.kind {
        Kind::Map(m) => m,
        _ => &[],
    }
}

impl Core {
    /// The conditions of an inline property map.
    fn inline(&mut self, props: &Expr, name: &str) {
        for (key, value) in entries(props) {
            let read = plain(
                Kind::Prop(
                    Box::new(plain(Kind::Var(name.into()), props.pos)),
                    key.clone(),
                ),
                props.pos,
            );
            self.conditions.push(plain(
                Kind::Binary(Op::Eq, Box::new(read), Box::new(value.clone())),
                props.pos,
            ));
        }
    }

    fn label(&mut self, v: &Variable, class: &NamedNode) {
        self.sink.bgp.push(alg::typed(v, class));
        self.anchored.insert(v.clone());
        self.touched.insert(v.clone());
        if let Some((_, labels)) = self.nodes.iter_mut().find(|(n, _)| n == v) {
            labels.push(class.clone());
        }
    }
}

/// The argument of `id(x)` or `elementId(x)`.
fn identifier(e: &Expr) -> Option<&Expr> {
    match &e.kind {
        Kind::Call { name, args, .. } if matches!(name.as_str(), "id" | "elementid") => {
            match args.as_slice() {
                [a] => Some(a),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Read a relationship's identifier (spec F01 §5.4): the reifier, if it has one, and the
/// triple.
fn relationship_id(text: &str) -> Option<(Option<NamedOrBlankNode>, oxrdf::Triple)> {
    if !text.starts_with("<<(") {
        return None;
    }
    let Term::Triple(t) = Term::from_str(text).ok()? else {
        return None;
    };
    let (reifier, triple) = if t.predicate.as_str() == RDF_REIFIES {
        let Term::Triple(inner) = t.object else {
            return None;
        };
        (Some(t.subject), *inner)
    } else {
        (None, *t)
    };
    let relationship = matches!(triple.object, Term::NamedNode(_) | Term::BlankNode(_))
        && triple.predicate.as_ref() != rdf::TYPE
        && triple.predicate.as_str() != RDF_REIFIES;
    relationship.then_some((reifier, triple))
}

fn undefined(name: &Var) -> crate::error::CypherError {
    semantic(
        name.pos,
        "UndefinedVariable",
        format!("the variable '{}' is not defined", name.name),
    )
}

fn rel_conflict(name: &Var) -> crate::error::CypherError {
    semantic(
        name.pos,
        "VariableTypeConflict",
        format!("the variable '{}' is not a relationship", name.name),
    )
}

/// Whether a predicate can be a relationship type.
fn relationship_type(p: &Variable) -> E {
    alg::and(
        alg::not(alg::same(alg::var(p), E::NamedNode(rdf::TYPE.into_owned()))),
        alg::not(alg::same(alg::var(p), alg::iri(&reifies()))),
    )
}

/// The inequality of two relationship identities, over their components. The predicates
/// are compared unless both are the same constant, since one reifier can have two triples
/// that differ in the predicate alone.
fn different(a: &Rel, b: &Rel) -> E {
    let mut parts = Vec::new();
    for (x, y) in [(&a.s, &b.s), (&a.o, &b.o)] {
        if x != y {
            parts.push(alg::same(alg::var(x), alg::var(y)));
        }
    }
    match (&a.t, &b.t) {
        (Type::Const(x), Type::Const(y)) if x == y => {}
        (x, y) => parts.push(alg::same(x.expr(), y.expr())),
    }
    if let (Some(x), Some(y)) = (&a.r, &b.r) {
        // two copies of one bare triple have no reifier to compare
        parts.push(E::Coalesce(vec![
            alg::same(alg::var(x), alg::var(y)),
            alg::boolean(true),
        ]));
    }
    alg::not(alg::all(parts).unwrap_or_else(|| alg::boolean(true)))
}

/// The property reads that make a condition false or null when they are null.
fn rejecting_reads<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    match &e.kind {
        // `x IS NOT NULL` is false for null, and never null itself
        Kind::IsNull(a, true) => strict_reads(a, out),
        _ => strict_reads(e, out),
    }
}

/// The property reads that make an expression null when they are null.
fn strict_reads<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    match &e.kind {
        Kind::Prop(base, _) if matches!(base.kind, Kind::Var(_)) => out.push(e),
        Kind::Binary(Op::Or | Op::And, ..) => {}
        Kind::Binary(Op::In, a, _) => strict_reads(a, out),
        Kind::Binary(_, a, b) => {
            strict_reads(a, out);
            strict_reads(b, out);
        }
        Kind::Not(a) | Kind::Neg(a) | Kind::Pos(a) => strict_reads(a, out),
        Kind::Call { name, args, .. }
            if matches!(
                name.as_str(),
                "toupper"
                    | "upper"
                    | "tolower"
                    | "lower"
                    | "trim"
                    | "ltrim"
                    | "rtrim"
                    | "size"
                    | "abs"
                    | "tostring"
                    | "tointeger"
                    | "tofloat"
                    | "toboolean"
                    | "left"
                    | "right"
                    | "substring"
                    | "lang"
                    | "datatype"
            ) =>
        {
            for a in args {
                strict_reads(a, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relationship_identifier_reads_back_into_its_triple() {
        let bare = "<<( <urn:a> <urn:p> <urn:b> )>>";
        let (r, t) = relationship_id(bare).unwrap();
        assert!(r.is_none());
        assert_eq!(t.predicate.as_str(), "urn:p");
        let reified = format!("<<( <urn:r> <{RDF_REIFIES}> {bare} )>>");
        let (r, t) = relationship_id(&reified).unwrap();
        assert_eq!(r.unwrap().to_string(), "<urn:r>");
        assert_eq!(t.object.to_string(), "<urn:b>");
        for no in [
            "urn:a",
            "_:b1",
            "<<( <urn:a> <urn:p> \"x\" )>>",
            "<<( <urn:a> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:c> )>>",
        ] {
            assert!(relationship_id(no).is_none(), "{no}");
        }
    }
}
