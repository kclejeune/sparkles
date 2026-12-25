//! Expressions (spec F01 §4 and §5.4). Null is an expression error, and the compiler
//! emits a plain SPARQL operator where the operand types show that it has Cypher's
//! answer, and an engine function of the Cypher view elsewhere.

use super::alg::{self, E, P};
use super::{Binding, Compiler, Entity, Ex, Rel, Table, Ty, Type, find, path};
use crate::ast::*;
use crate::error::{Code, Diagnostic, Pos, Result, later, semantic};
use crate::names::Role;
use crate::parser::unknown_function;
use crate::value::{Const, TEXT};
use oxrdf::Variable;
use spargebra::algebra::{AggregateExpression, AggregateFunction, Function, OrderExpression};
use spargebra::term::GroundTerm;
use std::collections::HashSet;
use std::sync::Arc;

/// The longest list that `range()` makes at compile time.
const MAX_RANGE: i128 = 2_000_000;

fn wrong_type(pos: Pos, message: impl Into<String>) -> crate::error::CypherError {
    semantic(pos, "InvalidArgumentType", message)
}

/// A name that DISTINCT or an aggregate took out of the scope of ORDER BY and WHERE.
pub(super) fn out_of_scope(pos: Pos, name: &str) -> crate::error::CypherError {
    semantic(
        pos,
        "UndefinedVariable",
        format!("'{name}' is not a column, and DISTINCT or an aggregate has replaced the rows"),
    )
}

fn no_properties(pos: Pos) -> crate::error::CypherError {
    Diagnostic::new(
        Code::Semantic,
        "InvalidArgumentType",
        "only a node, a relationship or a map has properties",
    )
    .kind("TypeError")
    .at(pos)
    .into()
}

impl Compiler<'_> {
    /// A constant in the algebra, or `None` for a map.
    fn literal(&mut self, c: &Const) -> Result<Option<Ex>> {
        self.embed_constant(c)?;
        Ok(match c {
            Const::Null => Some(Ex::null()),
            c => c.literal().map(|l| Ex::new(E::Literal(l), Ty::of(c), true)),
        })
    }

    /// The first variable outside of aggregates that is neither one of `names` nor in one
    /// of `keys`. Only a variable or a property counts as a key inside a larger
    /// expression, as in openCypher: `a.x + a.y` does not, however often it is written.
    pub(super) fn ungrouped<'e>(
        &mut self,
        e: &'e Expr,
        keys: &[&Expr],
        names: &HashSet<&str>,
    ) -> Result<Option<(&'e str, Pos)>> {
        self.meter.tick()?;
        if e.is_aggregate() {
            return Ok(None);
        }
        if matches!(e.kind, Kind::Var(_) | Kind::Prop(..)) {
            for k in keys {
                self.meter.tick()?;
                if *k == e {
                    return Ok(None);
                }
            }
        }
        if let Kind::Var(v) | Kind::Projection(Var { name: v, .. }, _) = &e.kind
            && !names.contains(v.as_str())
        {
            let bare = matches!(&e.kind, Kind::Var(_));
            let key = !bare
                && keys
                    .iter()
                    .any(|k| matches!(&k.kind, Kind::Var(name) if name == v));
            if !key {
                return Ok(Some((v.as_str(), e.pos)));
            }
        }
        for c in e.children() {
            if let Some(found) = self.ungrouped(c, keys, names)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    /// The value of a parameter, converted once.
    fn parameter(&mut self, name: &str, pos: Pos) -> Result<Const> {
        if let Some(c) = self.converted.get(name) {
            return Ok(c.clone());
        }
        let Some(v) = self.params.get(name) else {
            return Err(Diagnostic::new(
                Code::Parameter,
                "MissingParameter",
                format!("the parameter ${name} has no value"),
            )
            .at(pos)
            .into());
        };
        let c = Const::from_json(v, &mut self.meter)?;
        self.converted.insert(name.to_string(), c.clone());
        Ok(c)
    }

    pub(super) fn lookup<'t>(&self, t: &'t Table, name: &str, pos: Pos) -> Result<&'t Binding> {
        find(&t.scope, name).ok_or_else(|| {
            if t.dropped.contains(name) {
                out_of_scope(pos, name)
            } else {
                semantic(
                    pos,
                    "UndefinedVariable",
                    format!("the variable '{name}' is not defined"),
                )
            }
        })
    }

    /// The value of an expression that is known before the query runs.
    pub(super) fn constant(&mut self, t: &Table, e: &Expr) -> Result<Option<Const>> {
        Ok(Some(match &e.kind {
            Kind::Null => Const::Null,
            Kind::Bool(b) => Const::Bool(*b),
            Kind::Int(n) => Const::Int(n.as_str().into()),
            Kind::Float(x) => Const::Float(*x),
            Kind::Str(s) => Const::Str(s.as_str().into()),
            Kind::Param(p) => self.parameter(p, e.pos)?,
            Kind::Var(v) => match find(&t.scope, v) {
                Some(Binding::Const(c)) => c.clone(),
                _ => return Ok(None),
            },
            Kind::List(items) => {
                self.meter.many(items.len(), 2 * size_of::<Const>())?;
                let mut out = Vec::with_capacity(items.len());
                for i in items {
                    match self.constant(t, i)? {
                        Some(c) => {
                            if let Const::Int(s) | Const::Str(s) = &c {
                                self.meter.many(1, s.len() + TEXT)?;
                            }
                            out.push(c);
                        }
                        None => return Ok(None),
                    }
                }
                Const::List(out.into())
            }
            Kind::Map(m) => {
                self.meter
                    .many(m.len(), 2 * size_of::<(Arc<str>, Const)>())?;
                let mut out = Vec::with_capacity(m.len());
                for (k, v) in m {
                    match self.constant(t, v)? {
                        Some(c) => {
                            self.meter.many(1, k.text.len() + TEXT)?;
                            if let Const::Int(s) | Const::Str(s) = &c {
                                self.meter.many(1, s.len() + TEXT)?;
                            }
                            out.push((k.text.as_str().into(), c));
                        }
                        None => return Ok(None),
                    }
                }
                Const::Map(out.into())
            }
            Kind::Prop(base, key) => {
                let Some(c) = self.constant(t, base)? else {
                    return Ok(None);
                };
                match c.get(&key.text) {
                    Some(v) => v,
                    None => {
                        return Err(no_properties(e.pos));
                    }
                }
            }
            Kind::Pos(a) => match self.constant(t, a)? {
                Some(c @ (Const::Int(_) | Const::Float(_))) => c,
                _ => return Ok(None),
            },
            Kind::Neg(a) => match self.constant(t, a)? {
                Some(Const::Int(n)) => Const::Int(match n.strip_prefix('-') {
                    Some(n) => n.into(),
                    None => format!("-{n}").into(),
                }),
                Some(Const::Float(x)) => Const::Float(-x),
                _ => return Ok(None),
            },
            Kind::Call { name, args, .. } if name == "range" => self.range(t, e.pos, args)?,
            _ => return Ok(None),
        }))
    }

    /// The list of a `range()`, admitted before it is built.
    fn range(&mut self, t: &Table, pos: Pos, args: &[Expr]) -> Result<Const> {
        let bounds = self.range_bounds(t, pos, args)?;
        if let Some((_, c)) = self.ranges.iter().find(|(b, _)| *b == bounds) {
            return Ok(c.clone());
        }
        let (from, step, count) = bounds;
        self.meter.many(count, 2 * size_of::<Const>() + TEXT + 20)?;
        let mut out = Vec::with_capacity(count);
        let mut n = from;
        for _ in 0..count {
            self.meter.tick()?;
            out.push(Const::Int(n.to_string().into()));
            n += step;
        }
        let list = Const::List(out.into());
        self.ranges.push((bounds, list.clone()));
        Ok(list)
    }

    /// The first number of a `range()`, its step and its length.
    pub(super) fn range_bounds(
        &mut self,
        t: &Table,
        pos: Pos,
        args: &[Expr],
    ) -> Result<(i128, i128, usize)> {
        if !(2..=3).contains(&args.len()) {
            return Err(arity(pos, "range"));
        }
        let mut bounds = Vec::new();
        for a in args {
            match self.constant(t, a)? {
                Some(Const::Int(n)) => bounds.push(n.parse::<i64>().map_err(|_| {
                    wrong_type(a.pos, "a bound of range() is outside the 64-bit integers")
                })?),
                Some(_) => return Err(wrong_type(a.pos, "range() needs integers")),
                None => {
                    self.check(t, a)?;
                    return Err(later(pos, "range() with computed bounds"));
                }
            }
        }
        let step = bounds.get(2).copied().unwrap_or(1);
        if step == 0 {
            return Err(Diagnostic::new(
                Code::Semantic,
                "NumberOutOfRange",
                "the step of range() cannot be zero",
            )
            .kind("ArgumentError")
            .at(pos)
            .into());
        }
        let (from, to, step) = (
            i128::from(bounds[0]),
            i128::from(bounds[1]),
            i128::from(step),
        );
        let count = ((to - from) / step + 1).max(0);
        let empty = (to - from).signum() * step.signum() < 0;
        if !empty && count > MAX_RANGE {
            return Err(Diagnostic::new(
                Code::Semantic,
                "NumberOutOfRange",
                format!("range() makes at most {MAX_RANGE} numbers"),
            )
            .kind("ArgumentError")
            .at(pos)
            .into());
        }
        // at most `MAX_RANGE`
        let count = if empty { 0 } else { count as usize };
        Ok((from, step, count))
    }

    /// Report an undefined variable of an expression that is refused for another reason.
    fn check(&self, t: &Table, e: &Expr) -> Result<()> {
        let mut out = Ok(());
        e.walk(&mut |x| {
            if out.is_ok()
                && let Kind::Var(v) = &x.kind
            {
                out = self.lookup(t, v, x.pos).map(drop);
            }
        });
        out
    }

    /// The node or relationship an expression names, if it names one directly.
    pub(super) fn entity(&mut self, t: &mut Table, e: &Expr) -> Result<Option<Entity>> {
        let computed = t.subst.iter().find(|(x, _)| x == e).map(|(_, b)| b.clone());
        let binding = match (computed, &e.kind) {
            (Some(b), _) => b,
            (None, Kind::Var(v)) => self.lookup(t, v, e.pos)?.clone(),
            (None, Kind::Call { name, args, .. })
                if matches!(name.as_str(), "startnode" | "endnode") && args.len() == 1 =>
            {
                let Some(Entity::Rel(r)) = self.entity(t, &args[0])? else {
                    return Ok(None);
                };
                return Ok(Some(Entity::Node(self.endpoint(t, &r, name))));
            }
            _ => return Ok(None),
        };
        Ok(match binding {
            Binding::Node(v) => Some(Entity::Node(v)),
            Binding::Rel(r) => Some(Entity::Rel(r)),
            _ => None,
        })
    }

    /// The node that `startNode()` or `endNode()` gives. A node of the rows so far stays
    /// bound when an OPTIONAL MATCH from it fails, so the end of a relationship that may
    /// be null is a variable of its own, which is null with the relationship.
    fn endpoint(&mut self, t: &mut Table, r: &Rel, name: &str) -> Variable {
        let end = if name == "startnode" { &r.s } else { &r.o };
        let presence = r.presence();
        if *end == presence || !t.is_nullable(&presence) {
            return end.clone();
        }
        let wanted = (presence, end.clone());
        if let Some((_, v)) = t.home(&wanted.0).ends.iter().find(|(k, _)| *k == wanted) {
            return v.clone();
        }
        let v = self.var(&format!("{}_{name}", end.as_str()));
        let home = t.home(&wanted.0);
        home.extend(
            &v,
            alg::iff(E::Bound(wanted.0.clone()), alg::var(end), alg::null()),
        );
        home.nullable.insert(v.clone());
        home.ends.push((wanted, v.clone()));
        v
    }

    fn value(&mut self, t: &Table, b: &Binding, pos: Pos) -> Result<Ex> {
        Ok(match b {
            Binding::Node(v) => Ex::new(alg::var(v), Ty::Node, !t.is_nullable(v)),
            Binding::Cell(v, ty) => Ex::new(alg::var(v), *ty, !t.is_nullable(v)),
            Binding::Rel(r) => Ex::new(r.identity(), Ty::Rel, !t.is_nullable(&r.presence())),
            Binding::Path(p) => Ex::new(path(p), Ty::List, false),
            Binding::Const(c) => match self.literal(c)? {
                Some(x) => x,
                None => return Err(later(pos, "a map as a value outside the final RETURN")),
            },
            Binding::Row(..) | Binding::Map(_) => {
                return Err(later(pos, "a map as a value outside the final RETURN"));
            }
        })
    }

    // ----------------------------------------------------------- expressions ------

    pub(super) fn expr(&mut self, t: &mut Table, e: &Expr) -> Result<Ex> {
        if let Some(b) = t.subst.iter().find(|(x, _)| x == e).map(|(_, b)| b.clone()) {
            return self.value(t, &b, e.pos);
        }
        if let Some(c) = self.constant(t, e)? {
            return self
                .literal(&c)?
                .ok_or_else(|| later(e.pos, "a map as a value outside the final RETURN"));
        }
        match &e.kind {
            Kind::Var(v) => {
                let b = self.lookup(t, v, e.pos)?.clone();
                self.value(t, &b, e.pos)
            }
            Kind::Prop(base, key) => self.read(t, e, base, key),
            Kind::HasLabels(base, labels) => self.has_labels(t, base, labels, e.pos),
            Kind::Not(a) => {
                let x = self.operand(t, a, "a boolean is needed here")?;
                let some = x.some && x.ty == Ty::Bool;
                Ok(Ex::new(alg::not(self.boolean(x, a.pos)?), Ty::Bool, some))
            }
            Kind::Neg(a) | Kind::Pos(a) => {
                let x = self.expr(t, a)?;
                self.numeric(&x, a.pos)?;
                let y = if matches!(e.kind, Kind::Neg(_)) {
                    E::UnaryMinus(Box::new(x.e))
                } else {
                    E::UnaryPlus(Box::new(x.e))
                };
                Ok(Ex::new(y, x.ty, x.some && x.ty.is_number()))
            }
            Kind::Binary(op, a, b) => self.binary(t, e, *op, a, b),
            Kind::IsNull(a, negated) => {
                let bound = self.present(t, a)?;
                Ok(Ex::new(
                    if *negated { bound } else { alg::not(bound) },
                    Ty::Bool,
                    true,
                ))
            }
            Kind::Case {
                operand,
                arms,
                otherwise,
            } => self.case(t, operand.as_deref(), arms, otherwise.as_deref()),
            Kind::Call {
                name,
                distinct,
                args,
            } => {
                if e.is_aggregate() {
                    return Err(semantic(
                        e.pos,
                        "InvalidAggregation",
                        "an aggregate can stand only in RETURN, WITH and their ORDER BY",
                    ));
                }
                if *distinct {
                    return Err(semantic(
                        e.pos,
                        "InvalidArgumentType",
                        format!("DISTINCT has no meaning in {name}()"),
                    ));
                }
                self.function(t, e, name, args)
            }
            Kind::CountStar => Err(semantic(
                e.pos,
                "InvalidAggregation",
                "an aggregate can stand only in RETURN, WITH and their ORDER BY",
            )),
            Kind::Pattern(p) => self.predicate(t, p, e.pos),
            Kind::List(items) => {
                self.meter.many(items.len(), size_of::<E>())?;
                let mut out = Vec::with_capacity(items.len());
                for i in items {
                    out.push(self.expr(t, i)?.e);
                }
                Ok(Ex::new(alg::spk("cypherList", out), Ty::List, true))
            }
            Kind::Map(_) | Kind::Projection(..) => {
                self.check(t, e)?;
                Err(later(e.pos, "a map as a value outside the final RETURN"))
            }
            Kind::Null
            | Kind::Bool(_)
            | Kind::Int(_)
            | Kind::Float(_)
            | Kind::Str(_)
            | Kind::Param(_) => Ok(Ex::null()),
        }
    }

    /// `base.key`
    fn read(&mut self, t: &mut Table, e: &Expr, base: &Expr, key: &Name) -> Result<Ex> {
        if let Some(owner) = self.entity(t, base)? {
            let Some(p) = self.resolve(Role::Key, key)? else {
                return Ok(Ex::null());
            };
            let Some(subject) = owner.subject().cloned() else {
                return Ok(Ex::null());
            };
            return self.property(t, &subject, &p, e);
        }
        if let Kind::Var(v) = &base.kind {
            match self.lookup(t, v, base.pos)?.clone() {
                Binding::Row(_, rows) => {
                    if let Some((_, v, ty, nullable)) =
                        rows.columns.iter().find(|(k, ..)| *k == key.text)
                    {
                        return Ok(Ex::new(alg::var(v), *ty, !nullable && !t.is_nullable(v)));
                    }
                    let nested = rows.values.iter().any(
                        |r| matches!(r, Const::Map(m) if m.iter().any(|(k, _)| **k == *key.text)),
                    );
                    if nested {
                        return Err(later(e.pos, "a nested map in the rows of UNWIND"));
                    }
                    return Ok(Ex::null());
                }
                Binding::Map(m) => {
                    return match m.iter().find(|(k, _)| *k == key.text) {
                        Some((_, b)) => self.value(t, b, e.pos),
                        None => Ok(Ex::null()),
                    };
                }
                Binding::Path(_) => return Err(wrong_type(e.pos, "a path has no properties")),
                _ => {}
            }
        }
        let x = self.expr(t, base)?;
        match x.ty {
            Ty::Null => Ok(Ex::null()),
            Ty::Any | Ty::Stored | Ty::Rel | Ty::Node => {
                Err(later(e.pos, "a property of a computed value"))
            }
            _ => Err(no_properties(e.pos)),
        }
    }

    fn has_labels(&mut self, t: &mut Table, base: &Expr, labels: &[Name], pos: Pos) -> Result<Ex> {
        let (test, guard) = match self.entity(t, base)? {
            Some(Entity::Node(v)) => {
                let mut patterns = Vec::new();
                let mut known = true;
                for l in labels {
                    match self.resolve(Role::Label, l)? {
                        Some(c) => patterns.push(alg::typed(&v, &c)),
                        None => known = false,
                    }
                }
                let test = if known {
                    alg::exists(alg::bgp(patterns))
                } else {
                    alg::boolean(false)
                };
                (test, v)
            }
            Some(Entity::Rel(r)) => {
                let mut tests = Vec::new();
                for l in labels {
                    tests.push(match self.resolve(Role::Type, l)? {
                        Some(p) => alg::same(r.t.expr(), alg::iri(&p)),
                        None => alg::boolean(false),
                    });
                }
                (
                    alg::all(tests).unwrap_or_else(|| alg::boolean(true)),
                    r.presence(),
                )
            }
            None => {
                let x = self.expr(t, base)?;
                if x.ty == Ty::Null {
                    return Ok(Ex::null());
                }
                return Err(wrong_type(pos, "a label test needs a node"));
            }
        };
        Ok(if t.is_nullable(&guard) {
            Ex::new(
                alg::iff(E::Bound(guard), test, alg::null()),
                Ty::Bool,
                false,
            )
        } else {
            Ex::new(test, Ty::Bool, true)
        })
    }

    /// Whether an expression is not null.
    fn present(&mut self, t: &mut Table, e: &Expr) -> Result<E> {
        // reading every column of a map would only find out whether the map is one
        if let Kind::Var(v) = &e.kind {
            match self.lookup(t, v, e.pos)?.clone() {
                Binding::Row(v, _) => return Ok(E::Bound(v)),
                Binding::Map(_) => return Ok(alg::boolean(true)),
                Binding::Const(c) => return Ok(alg::boolean(c != Const::Null)),
                Binding::Rel(r) => {
                    let p = r.presence();
                    return Ok(if t.is_nullable(&p) {
                        E::Bound(p)
                    } else {
                        alg::boolean(true)
                    });
                }
                _ => {}
            }
        }
        if let Some(c) = self.constant(t, e)? {
            return Ok(alg::boolean(c != Const::Null));
        }
        let x = self.expr(t, e)?;
        Ok(match x.e {
            _ if x.some => alg::boolean(true),
            E::Variable(v) => E::Bound(v),
            e => alg::holds(alg::spk("cypherBound", vec![e])),
        })
    }

    /// The expression as a boolean operand.
    pub(super) fn boolean(&self, x: Ex, pos: Pos) -> Result<E> {
        match x.ty {
            Ty::Bool | Ty::Null => Ok(x.e),
            Ty::Any | Ty::Stored => Ok(alg::spk("cypherBool", vec![x.e])),
            _ => Err(wrong_type(pos, "a boolean is needed here")),
        }
    }

    fn numeric(&self, x: &Ex, pos: Pos) -> Result<()> {
        if x.ty.is_number() || x.ty.is_open() || x.ty == Ty::Null {
            Ok(())
        } else {
            Err(wrong_type(pos, "a number is needed here"))
        }
    }

    /// The text of a string operand, without its language tag.
    pub(super) fn text(&self, x: Ex, pos: Pos) -> Result<E> {
        match x.ty {
            Ty::Plain | Ty::Null => Ok(x.e),
            Ty::Str | Ty::Any | Ty::Stored => Ok(alg::spk("cypherStr", vec![x.e])),
            _ => Err(wrong_type(pos, "a string is needed here")),
        }
    }

    /// Cypher's `=`: false for values of different types, null with a null.
    pub(super) fn equality(&self, a: Ex, b: Ex) -> Ex {
        // lists that hold a null can compare as null
        let lists = a.ty.may_be_list() && b.ty.may_be_list();
        let some = a.some && b.some && !lists;
        let graph = |t: Ty| matches!(t, Ty::Node | Ty::Rel);
        let e = if a.ty == Ty::Null || b.ty == Ty::Null {
            return Ex::null();
        } else if graph(a.ty) && a.ty == b.ty {
            alg::same(a.e, b.e)
        } else if a.ty.comparable(b.ty) {
            alg::equal(a.e, b.e)
        } else {
            alg::spk("cypherEq", vec![a.e, b.e])
        };
        Ex::new(e, Ty::Bool, some)
    }

    /// An operand that cannot be a map, which is a wrong type here and not a feature of a
    /// later phase.
    fn operand(&mut self, t: &mut Table, e: &Expr, needs: &str) -> Result<Ex> {
        if matches!(e.kind, Kind::Map(_) | Kind::Projection(..)) {
            self.check(t, e)?;
            return Err(wrong_type(e.pos, needs));
        }
        self.expr(t, e)
    }

    fn binary(&mut self, t: &mut Table, e: &Expr, op: Op, a: &Expr, b: &Expr) -> Result<Ex> {
        if op == Op::In {
            return self.contained(t, a, b);
        }
        let needs = match op {
            Op::And | Op::Or | Op::Xor => Some("a boolean is needed here"),
            Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::Pow => Some("a number is needed here"),
            _ => None,
        };
        let (x, y) = match needs {
            Some(needs) => (self.operand(t, a, needs)?, self.operand(t, b, needs)?),
            None => (self.expr(t, a)?, self.expr(t, b)?),
        };
        let some = x.some && y.some;
        let pair = |x: E, y: E| (Box::new(x), Box::new(y));
        Ok(match op {
            Op::And | Op::Or | Op::Xor => {
                let some = some && x.ty == Ty::Bool && y.ty == Ty::Bool;
                let (x, y) = (self.boolean(x, a.pos)?, self.boolean(y, b.pos)?);
                let e = match op {
                    Op::And => alg::and(x, y),
                    Op::Or => alg::or(x, y),
                    _ => alg::not(alg::equal(x, y)),
                };
                Ex::new(e, Ty::Bool, some)
            }
            Op::Eq => self.equality(x, y),
            Op::Ne => {
                let x = self.equality(x, y);
                if x.ty == Ty::Null {
                    x
                } else {
                    Ex::new(alg::not(x.e), Ty::Bool, x.some)
                }
            }
            Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                if x.ty == Ty::Null || y.ty == Ty::Null {
                    return Ok(Ex::null());
                }
                let some = some
                    && x.ty.comparable(y.ty)
                    && !matches!(x.ty, Ty::Str)
                    && !matches!(y.ty, Ty::Str);
                let (x, y) = pair(x.e, y.e);
                let e = match op {
                    Op::Lt => E::Less(x, y),
                    Op::Le => E::LessOrEqual(x, y),
                    Op::Gt => E::Greater(x, y),
                    _ => E::GreaterOrEqual(x, y),
                };
                Ex::new(e, Ty::Bool, some)
            }
            Op::Add => self.add(x, y, e.pos)?,
            Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::Pow => {
                self.numeric(&x, a.pos)?;
                self.numeric(&y, b.pos)?;
                if x.ty == Ty::Null || y.ty == Ty::Null {
                    return Ok(Ex::null());
                }
                let ty = match (x.ty, y.ty) {
                    (Ty::Int, Ty::Int) => Ty::Int,
                    (a, b) if a.is_number() && b.is_number() => Ty::Float,
                    _ => Ty::Any,
                };
                let known = ty != Ty::Any;
                match op {
                    Op::Sub => {
                        let (x, y) = pair(x.e, y.e);
                        Ex::new(E::Subtract(x, y), ty, some && known)
                    }
                    Op::Mul => {
                        let (x, y) = pair(x.e, y.e);
                        Ex::new(E::Multiply(x, y), ty, some && known)
                    }
                    Op::Div if ty == Ty::Float => {
                        let (x, y) = pair(x.e, y.e);
                        Ex::new(E::Divide(x, y), ty, false)
                    }
                    Op::Div => Ex::new(alg::spk("cypherDiv", vec![x.e, y.e]), ty, false),
                    Op::Mod => Ex::new(alg::xpath("numeric-mod", vec![x.e, y.e]), ty, false),
                    _ => Ex::new(
                        alg::double(alg::math("pow", vec![x.e, y.e])),
                        Ty::Float,
                        false,
                    ),
                }
            }
            Op::StartsWith | Op::EndsWith | Op::Contains => {
                // another type is null in openCypher, not an error
                let text = |x: Ex| match x.ty {
                    Ty::Plain | Ty::Null => x.e,
                    _ => alg::spk("cypherStr", vec![x.e]),
                };
                let some = some && x.ty.is_string() && y.ty.is_string();
                let f = match op {
                    Op::StartsWith => Function::StrStarts,
                    Op::EndsWith => Function::StrEnds,
                    _ => Function::Contains,
                };
                Ex::new(alg::call(f, vec![text(x), text(y)]), Ty::Bool, some)
            }
            Op::Matches => {
                if let Some(Const::Str(p)) = self.constant(t, b)? {
                    check_regex(&p, b.pos)?;
                    let whole = alg::string(format!("^(?:{p})$"));
                    let text = self.text(x, a.pos)?;
                    // `.` leaves out line ends, and `$` is the end of the text
                    return Ok(Ex::new(
                        alg::call(Function::Regex, vec![text, whole]),
                        Ty::Bool,
                        false,
                    ));
                }
                let (x, y) = (self.text(x, a.pos)?, self.text(y, b.pos)?);
                let whole = alg::call(
                    Function::Concat,
                    vec![alg::string("^(?:"), y, alg::string(")$")],
                );
                Ex::new(alg::call(Function::Regex, vec![x, whole]), Ty::Bool, false)
            }
            Op::In => unreachable!("handled above"),
        })
    }

    fn add(&self, x: Ex, y: Ex, pos: Pos) -> Result<Ex> {
        if x.ty == Ty::Null || y.ty == Ty::Null {
            return Ok(Ex::null());
        }
        let some = x.some && y.some;
        if x.ty.is_number() && y.ty.is_number() {
            let ty = if x.ty == Ty::Int && y.ty == Ty::Int {
                Ty::Int
            } else {
                Ty::Float
            };
            return Ok(Ex::new(E::Add(Box::new(x.e), Box::new(y.e)), ty, some));
        }
        if x.ty == Ty::Plain && y.ty == Ty::Plain {
            return Ok(Ex::new(
                alg::call(Function::Concat, vec![x.e, y.e]),
                Ty::Plain,
                some,
            ));
        }
        let ty = if x.ty == Ty::List || y.ty == Ty::List {
            Ty::List
        } else if x.ty.is_string() || y.ty.is_string() {
            // a list and a string make a list, and an unknown operand may be a list
            if x.ty.is_open() || y.ty.is_open() {
                Ty::Any
            } else {
                Ty::Plain
            }
        } else {
            if [x.ty, y.ty]
                .iter()
                .any(|t| matches!(t, Ty::Bool | Ty::Node | Ty::Rel))
            {
                return Err(wrong_type(pos, "+ needs numbers, strings or lists"));
            }
            Ty::Any
        };
        Ok(Ex::new(alg::spk("cypherAdd", vec![x.e, y.e]), ty, false))
    }

    /// `'key' IN keys(base)`: null when the node, relationship or map is.
    fn has_key(&mut self, t: &mut Table, base: &Expr, key: Name, pos: Pos) -> Result<Ex> {
        let Some(owner) = self.entity(t, base)? else {
            let there = self.present(t, base)?;
            let read = Expr {
                kind: Kind::Prop(Box::new(base.clone()), key),
                pos,
                depth: base.depth + 1,
            };
            let test = self.present(t, &read)?;
            return Ok(if there == alg::boolean(true) {
                Ex::new(test, Ty::Bool, true)
            } else {
                Ex::new(alg::iff(there, test, alg::null()), Ty::Bool, false)
            });
        };
        let known = self.resolve(Role::Key, &key)?;
        let test = match (known, owner.subject().cloned()) {
            (Some(p), Some(subject)) => {
                let on = self.key(t, &subject);
                let o = self.var("value");
                alg::exists(alg::filter(
                    alg::bgp(vec![alg::tp(on, p, o.clone())]),
                    Some(alg::literal_check(&o)),
                ))
            }
            // no node has the key, or the relationship has no reifier to hold one
            _ => alg::boolean(false),
        };
        let guard = match owner {
            Entity::Node(v) => v,
            Entity::Rel(r) => r.presence(),
        };
        Ok(if t.is_nullable(&guard) {
            Ex::new(
                alg::iff(E::Bound(guard), test, alg::null()),
                Ty::Bool,
                false,
            )
        } else {
            Ex::new(test, Ty::Bool, true)
        })
    }

    /// `x IN list`
    fn contained(&mut self, t: &mut Table, a: &Expr, b: &Expr) -> Result<Ex> {
        // membership in the labels or keys of a node is a pattern
        if let Kind::Call { name, args, .. } = &b.kind
            && let [arg] = args.as_slice()
            && matches!(name.as_str(), "labels" | "keys")
            && let Some(Const::Str(s)) = self.constant(t, a)?
        {
            let wanted = Name {
                text: s.to_string(),
                form: Form::Quoted,
                pos: a.pos,
            };
            if name == "labels" {
                return self.has_labels(t, arg, &[wanted], b.pos);
            }
            return self.has_key(t, arg, wanted, a.pos);
        }
        let Some(list) = self.constant(t, b)? else {
            let y = self.expr(t, b)?;
            if !y.ty.may_be_list() && !matches!(y.ty, Ty::Stored | Ty::Null) {
                return Err(wrong_type(b.pos, "IN needs a list"));
            }
            return Err(later(b.pos, "IN with a computed list"));
        };
        let items = match list {
            Const::Null => {
                self.expr(t, a)?;
                return Ok(Ex::null());
            }
            Const::List(items) => items,
            _ => return Err(wrong_type(b.pos, "IN needs a list")),
        };
        let x = self.expr(t, a)?;
        if items.is_empty() {
            return Ok(Ex::new(alg::boolean(false), Ty::Bool, true));
        }
        if x.ty == Ty::Null {
            return Ok(Ex::null());
        }
        let mut plain = true;
        // with the operand, which the general comparison puts in front
        self.meter.many(items.len() + 1, size_of::<E>())?;
        let mut list = Vec::with_capacity(items.len() + 1);
        for c in &*items {
            plain &= x.ty.comparable(Ty::of(c));
            list.push(match self.literal(c)? {
                Some(l) => l.e,
                None => return Err(later(b.pos, "a map inside a list value")),
            });
        }
        // a list that holds a null can compare as null with another list
        let lists = x.ty.may_be_list() && items.iter().any(|c| matches!(c, Const::List(_)));
        let some = x.some && !lists && !items.contains(&Const::Null);
        let e = if plain {
            E::In(Box::new(x.e), list)
        } else {
            list.insert(0, x.e);
            alg::spk("cypherIn", list)
        };
        Ok(Ex::new(e, Ty::Bool, some))
    }

    fn case(
        &mut self,
        t: &mut Table,
        operand: Option<&Expr>,
        arms: &[(Expr, Expr)],
        otherwise: Option<&Expr>,
    ) -> Result<Ex> {
        let before = self.embedded;
        let operand = match operand {
            Some(e) => Some(self.expr(t, e)?),
            None => None,
        };
        // each arm repeats the operand with its constants
        let repeated = self.embedded - before;
        let mut out = match otherwise {
            Some(e) => self.expr(t, e)?,
            None => Ex::null(),
        };
        for (test, value) in arms.iter().rev() {
            let c = self.expr(t, test)?;
            let c = match &operand {
                Some(x) => {
                    self.embed(repeated)?;
                    self.equality(x.clone(), c)
                }
                None => {
                    let some = c.some;
                    Ex::new(self.boolean(c, test.pos)?, Ty::Bool, some)
                }
            };
            let v = self.expr(t, value)?;
            let some = v.some && out.some;
            let ty = v.ty.or(out.ty);
            let c = if c.some { c.e } else { alg::holds(c.e) };
            out = Ex::new(alg::iff(c, v.e, out.e), ty, some);
        }
        Ok(out)
    }

    // ------------------------------------------------------------- functions ------

    fn function(&mut self, t: &mut Table, e: &Expr, name: &str, args: &[Expr]) -> Result<Ex> {
        let pos = e.pos;
        let need = |ok: bool| if ok { Ok(()) } else { Err(arity(pos, name)) };
        // functions of a node, a relationship or a path
        match name {
            "labels" | "type" | "id" | "elementid" | "startnode" | "endnode" | "keys"
            | "properties" | "nodes" | "relationships" | "rels" | "length" | "iri" => {
                need(args.len() == 1)?;
                return self.graph_function(t, e, name, &args[0]);
            }
            "exists" => {
                need(args.len() == 1)?;
                if let Kind::Pattern(p) = &args[0].kind {
                    return self.predicate(t, p, pos);
                }
                if !matches!(args[0].kind, Kind::Prop(..)) {
                    return Err(wrong_type(pos, "exists() needs a property or a pattern"));
                }
                return Ok(Ex::new(self.present(t, &args[0])?, Ty::Bool, true));
            }
            "size" if matches!(args, [a] if matches!(a.kind, Kind::Pattern(_))) => {
                return Err(later(pos, "size() of a pattern"));
            }
            "coalesce" => {
                need(!args.is_empty())?;
                let mut list = Vec::new();
                let (mut ty, mut some) = (Ty::Null, false);
                for a in args {
                    let x = self.expr(t, a)?;
                    if x.ty != Ty::Null && !some {
                        ty = ty.or(x.ty);
                        some = x.some;
                        list.push(x.e);
                    }
                }
                return Ok(match list.len() {
                    0 => Ex::null(),
                    _ => Ex::new(E::Coalesce(list), ty, some),
                });
            }
            "timestamp" => {
                need(args.is_empty())?;
                return Ok(Ex::new(alg::integer(self.now), Ty::Int, true));
            }
            "split" => {
                need(args.len() == 2)?;
                return Err(later(pos, "split() outside the final RETURN"));
            }
            "head" | "last" | "tail" | "tobooleanlist" | "tointegerlist" | "tofloatlist"
            | "tostringlist" | "isempty" => {
                return Err(later(pos, "list functions"));
            }
            "date" | "datetime" | "localdatetime" | "time" | "localtime" | "duration" => {
                return Err(later(pos, "temporal constructors"));
            }
            "point" | "distance" => {
                return Err(crate::error::unsupported(
                    pos,
                    name,
                    "spatial values are not supported. Use the GeoSPARQL functions of SPARQL.",
                ));
            }
            _ => {}
        }
        let mut xs = Vec::with_capacity(args.len());
        for a in args {
            xs.push((self.expr(t, a)?, a.pos));
        }
        let n = xs.len();
        let mut xs = xs.into_iter();
        let mut next = || xs.next().unwrap_or_else(|| (Ex::null(), pos));
        let string = |e: E| Ex::new(e, Ty::Plain, false);
        let float = |e: E| Ex::new(e, Ty::Float, false);
        Ok(match name {
            "toupper" | "upper" | "tolower" | "lower" => {
                need(n == 1)?;
                let (x, p) = next();
                let f = if name.ends_with("upper") {
                    Function::UCase
                } else {
                    Function::LCase
                };
                string(alg::call(f, vec![self.text(x, p)?]))
            }
            "trim" | "ltrim" | "rtrim" => {
                need(n == 1)?;
                let (x, p) = next();
                let pattern = match name {
                    "trim" => "^\\s+|\\s+$",
                    "ltrim" => "^\\s+",
                    _ => "\\s+$",
                };
                string(alg::call(
                    Function::Replace,
                    vec![self.text(x, p)?, alg::string(pattern), alg::string("")],
                ))
            }
            "substring" => {
                need(n == 2 || n == 3)?;
                let (x, p) = next();
                let mut list = vec![self.text(x, p)?];
                for _ in 1..n {
                    let (x, p) = next();
                    self.numeric(&x, p)?;
                    list.push(x.e);
                }
                string(alg::spk("cypherSubstring", list))
            }
            "left" | "right" => {
                need(n == 2)?;
                let (x, p) = next();
                let s = self.text(x, p)?;
                let (x, p) = next();
                self.numeric(&x, p)?;
                string(if name == "left" {
                    alg::spk("cypherSubstring", vec![s, alg::integer(0), x.e])
                } else {
                    alg::spk("cypherRight", vec![s, x.e])
                })
            }
            "replace" => {
                need(n == 3)?;
                let mut list = Vec::new();
                for _ in 0..3 {
                    let (x, p) = next();
                    list.push(self.text(x, p)?);
                }
                string(alg::spk("cypherReplace", list))
            }
            "reverse" => {
                need(n == 1)?;
                let (x, p) = next();
                if x.ty == Ty::List {
                    return Err(later(pos, "list functions"));
                }
                string(alg::spk("cypherReverse", vec![self.text(x, p)?]))
            }
            "size" => {
                need(n == 1)?;
                let (x, p) = next();
                if !x.ty.is_string() && !x.ty.is_open() && !matches!(x.ty, Ty::List | Ty::Null) {
                    return Err(wrong_type(p, "size() needs a string or a list"));
                }
                Ex::new(alg::spk("cypherSize", vec![x.e]), Ty::Int, false)
            }
            "tostring" | "tointeger" | "tofloat" | "toboolean" | "tostringornull"
            | "tointegerornull" | "tofloatornull" | "tobooleanornull" => {
                need(n == 1)?;
                let (x, p) = next();
                if matches!(x.ty, Ty::Node | Ty::Rel | Ty::List) {
                    return Err(wrong_type(p, format!("{name}() needs a scalar value")));
                }
                let (f, ty) = match name.trim_end_matches("ornull") {
                    "tostring" => ("cypherToString", Ty::Plain),
                    "tointeger" => ("cypherToInteger", Ty::Int),
                    "tofloat" => ("cypherToFloat", Ty::Float),
                    _ => ("cypherToBoolean", Ty::Bool),
                };
                let some = x.some && f == "cypherToString" && !x.ty.is_open();
                Ex::new(alg::spk(f, vec![x.e]), ty, some)
            }
            "lang" | "datatype" => {
                need(n == 1)?;
                let (x, _) = next();
                string(if name == "lang" {
                    alg::call(Function::Lang, vec![x.e])
                } else {
                    alg::call(
                        Function::Str,
                        vec![alg::call(Function::Datatype, vec![x.e])],
                    )
                })
            }
            "rand" => {
                need(n == 0)?;
                Ex::new(alg::call(Function::Rand, Vec::new()), Ty::Float, true)
            }
            "e" | "pi" => {
                need(n == 0)?;
                let x = if name == "e" {
                    std::f64::consts::E
                } else {
                    std::f64::consts::PI
                };
                Ex::new(E::Literal(oxrdf::Literal::from(x)), Ty::Float, true)
            }
            "abs" => {
                need(n == 1)?;
                let (x, p) = next();
                self.numeric(&x, p)?;
                Ex::new(alg::call(Function::Abs, vec![x.e]), x.ty, false)
            }
            "ceil" | "floor" | "round" => {
                need(n == 1)?;
                let (x, p) = next();
                self.numeric(&x, p)?;
                let f = match name {
                    "ceil" => Function::Ceil,
                    "floor" => Function::Floor,
                    _ => Function::Round,
                };
                float(alg::double(alg::call(f, vec![x.e])))
            }
            "sign" => {
                need(n == 1)?;
                let (x, p) = next();
                self.numeric(&x, p)?;
                Ex::new(alg::spk("cypherSign", vec![x.e]), Ty::Int, false)
            }
            "sqrt" | "exp" | "log" | "log10" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" => {
                need(n == 1)?;
                let (x, p) = next();
                self.numeric(&x, p)?;
                float(alg::math(name, vec![x.e]))
            }
            "atan2" => {
                need(n == 2)?;
                let (x, p) = next();
                let (y, q) = next();
                self.numeric(&x, p)?;
                self.numeric(&y, q)?;
                float(alg::math(name, vec![x.e, y.e]))
            }
            "cot" | "degrees" | "radians" | "haversin" => {
                need(n == 1)?;
                let (x, p) = next();
                self.numeric(&x, p)?;
                let number = |x: f64| E::Literal(oxrdf::Literal::from(x));
                let half_turn = 180.0 / std::f64::consts::PI;
                float(match name {
                    "cot" => {
                        E::Divide(Box::new(number(1.0)), Box::new(alg::math("tan", vec![x.e])))
                    }
                    "degrees" => E::Multiply(Box::new(x.e), Box::new(number(half_turn))),
                    "radians" => E::Divide(Box::new(x.e), Box::new(number(half_turn))),
                    _ => E::Divide(
                        Box::new(E::Subtract(
                            Box::new(number(1.0)),
                            Box::new(alg::math("cos", vec![x.e])),
                        )),
                        Box::new(number(2.0)),
                    ),
                })
            }
            _ => return Err(unknown_function(pos, name)),
        })
    }

    fn graph_function(&mut self, t: &mut Table, e: &Expr, name: &str, arg: &Expr) -> Result<Ex> {
        let Some(owner) = self.entity(t, arg)? else {
            let x = self.expr(t, arg)?;
            let path = matches!(self.binding_of(t, arg), Some(Binding::Path(_)));
            return Ok(match name {
                _ if x.ty == Ty::Null => Ex::null(),
                "nodes" | "relationships" | "rels" | "length" if path => {
                    let (f, ty) = match name {
                        "nodes" => ("cypherNodes", Ty::List),
                        "length" => ("cypherLength", Ty::Int),
                        _ => ("cypherRels", Ty::List),
                    };
                    Ex::new(alg::spk(f, vec![x.e]), ty, false)
                }
                "id" | "elementid" if matches!(x.ty, Ty::Node | Ty::Rel) => {
                    Ex::new(alg::spk("cypherElementId", vec![x.e]), Ty::Plain, x.some)
                }
                _ => {
                    return Err(wrong_type(
                        arg.pos,
                        format!("{name}() does not take this value"),
                    ));
                }
            });
        };
        Ok(match (name, owner) {
            ("id" | "elementid", owner) => {
                let (x, v) = match owner {
                    Entity::Node(v) => (alg::var(&v), v),
                    Entity::Rel(r) => (r.identity(), r.presence()),
                };
                Ex::new(
                    alg::spk("cypherElementId", vec![x]),
                    Ty::Plain,
                    !t.is_nullable(&v),
                )
            }
            ("iri", Entity::Node(v)) => Ex::new(
                alg::iff(
                    alg::call(Function::IsIri, vec![alg::var(&v)]),
                    alg::call(Function::Str, vec![alg::var(&v)]),
                    alg::null(),
                ),
                Ty::Plain,
                false,
            ),
            ("type", Entity::Rel(r)) => {
                let some = !t.is_nullable(&r.presence());
                match &r.t {
                    Type::Const(p) => {
                        let shown = alg::string(self.names.show(Role::Type, p));
                        if some {
                            Ex::new(shown, Ty::Plain, true)
                        } else {
                            Ex::new(
                                alg::iff(E::Bound(r.presence()), shown, alg::null()),
                                Ty::Plain,
                                false,
                            )
                        }
                    }
                    Type::Var(v) => self.type_name(t, v, some)?,
                }
            }
            ("startnode" | "endnode", Entity::Rel(r)) => {
                let v = self.endpoint(t, &r, name);
                Ex::new(alg::var(&v), Ty::Node, !t.is_nullable(&v))
            }
            ("labels", Entity::Node(v)) => {
                let list = self.name_list(t, &v, Role::Label)?;
                self.unless_null(t, v, list)
            }
            ("keys", Entity::Node(v)) => {
                let list = self.name_list(t, &v, Role::Key)?;
                self.unless_null(t, v, list)
            }
            ("keys", Entity::Rel(r)) => {
                // a reifier is null for a relationship without one, which has no keys
                let list = match &r.r {
                    Some(v) => self.name_list(t, v, Role::Key)?,
                    None => alg::spk("cypherList", Vec::new()),
                };
                self.unless_null(t, r.presence(), list)
            }
            ("properties", _) => {
                return Err(later(e.pos, "properties() outside the final RETURN"));
            }
            (_, Entity::Node(_)) => {
                return Err(wrong_type(
                    arg.pos,
                    format!("{name}() does not take a node"),
                ));
            }
            (_, Entity::Rel(_)) => {
                return Err(wrong_type(
                    arg.pos,
                    format!("{name}() does not take a relationship"),
                ));
            }
        })
    }

    /// A list of an entity, null when the entity is.
    fn unless_null(&self, t: &Table, guard: Variable, list: E) -> Ex {
        if t.is_nullable(&guard) {
            Ex::new(
                alg::iff(E::Bound(guard), list, alg::null()),
                Ty::List,
                false,
            )
        } else {
            Ex::new(list, Ty::List, true)
        }
    }

    fn binding_of(&self, t: &Table, e: &Expr) -> Option<Binding> {
        match &e.kind {
            Kind::Var(v) => find(&t.scope, v).cloned(),
            _ => t.subst.iter().find(|(x, _)| x == e).map(|(_, b)| b.clone()),
        }
    }

    /// The name of the predicate that a variable holds.
    fn type_name(&mut self, t: &mut Table, v: &Variable, some: bool) -> Result<Ex> {
        if let Some((_, x)) = t.home(v).types.iter().find(|(w, _)| w == v) {
            return Ok(x.clone());
        }
        let facts = self.names.facts.clone();
        self.embed_names(facts.predicates())?;
        let mut rows: Vec<Vec<Option<GroundTerm>>> = facts
            .predicates()
            .map(|p| {
                vec![
                    Some(GroundTerm::NamedNode(p.clone())),
                    Some(GroundTerm::Literal(oxrdf::Literal::new_simple_literal(
                        self.names.show(Role::Type, p),
                    ))),
                ]
            })
            .collect();
        rows.sort_by_cached_key(|r| format!("{r:?}"));
        let on = self.key(t, v);
        let name = self.var(&format!("{}_name", v.as_str()));
        let home = t.home(v);
        home.left_join(alg::values(vec![on, name.clone()], rows), None);
        home.bound.insert(name.clone());
        if !some {
            home.nullable.insert(name.clone());
        }
        let x = Ex::new(alg::var(&name), Ty::Plain, some);
        home.types.push((v.clone(), x.clone()));
        Ok(x)
    }

    /// Admit a `VALUES` table of the names of `list`.
    fn embed_names<'n>(&mut self, list: impl Iterator<Item = &'n oxrdf::NamedNode>) -> Result<()> {
        let mut bytes = 0;
        for i in list {
            // the name is at most the IRI with a prefix
            bytes += 2 * i.as_str().len() as u64 + 256;
        }
        self.embed(bytes)
    }

    /// `labels(n)` or `keys(n)` as a list of names, in the order of the names.
    fn name_list(&mut self, t: &mut Table, v: &Variable, role: Role) -> Result<E> {
        let facts = self.names.facts.clone();
        let list: Vec<&oxrdf::NamedNode> = match role {
            Role::Label => facts.classes().collect(),
            _ => facts.predicates().collect(),
        };
        self.embed_names(list.iter().copied())?;
        let rows = list
            .into_iter()
            .map(|i| {
                vec![
                    Some(GroundTerm::NamedNode(i.clone())),
                    Some(GroundTerm::Literal(oxrdf::Literal::new_simple_literal(
                        self.names.show(role, i),
                    ))),
                ]
            })
            .collect();
        let on = self.key(t, v);
        let (iri, name, out) = (self.var("iri"), self.var("name"), self.var("names"));
        let table = alg::values(vec![iri.clone(), name.clone()], rows);
        let read: P = match role {
            Role::Label => alg::bgp(vec![alg::tp(
                on.clone(),
                oxrdf::vocab::rdf::TYPE.into_owned(),
                iri.clone(),
            )]),
            _ => {
                let o = self.var("value");
                alg::distinct(alg::project(
                    alg::filter(
                        alg::bgp(vec![alg::tp(on.clone(), iri.clone(), o.clone())]),
                        Some(alg::literal_check(&o)),
                    ),
                    vec![on.clone(), iri.clone()],
                ))
            }
        };
        let group = P::Group {
            inner: Box::new(P::OrderBy {
                inner: Box::new(alg::join(read, table)),
                expression: vec![OrderExpression::Asc(alg::var(&name))],
            }),
            variables: vec![on.clone()],
            aggregates: vec![(
                out.clone(),
                AggregateExpression::FunctionCall {
                    name: AggregateFunction::Custom(oxrdf::NamedNode::new_unchecked(
                        sparkles_core::sparql::cypher::COLLECT,
                    )),
                    expr: alg::var(&name),
                    distinct: false,
                },
            )],
        };
        let home = t.home(v);
        home.left_join(alg::project(group, vec![on, out.clone()]), None);
        home.bound.insert(out.clone());
        home.nullable.insert(out.clone());
        Ok(E::Coalesce(vec![
            alg::var(&out),
            alg::spk("cypherList", Vec::new()),
        ]))
    }
}

fn arity(pos: Pos, name: &str) -> crate::error::CypherError {
    semantic(
        pos,
        "InvalidNumberOfArguments",
        format!("{name}() has another number of arguments"),
    )
}

/// Refuse the constructs of Java's regular expressions that the engine reads otherwise or
/// not at all: look-around, back-references, possessive quantifiers and atomic groups.
fn check_regex(pattern: &str, pos: Pos) -> Result<()> {
    let refuse = |what: &str| {
        Err(semantic(
            pos,
            "InvalidRegularExpression",
            format!("a regular expression cannot have {what}"),
        ))
    };
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    let mut class = false;
    while i < chars.len() {
        let next = chars.get(i + 1).copied();
        match chars[i] {
            '\\' => {
                match next {
                    Some('1'..='9' | 'k') if !class => return refuse("a back-reference"),
                    Some('Q' | 'E' | 'G' | 'Z' | 'R' | 'X') => {
                        return refuse("\\Q, \\E, \\G, \\Z, \\R or \\X");
                    }
                    _ => {}
                }
                i += 1;
            }
            '[' => class = true,
            ']' => class = false,
            '(' if !class && next == Some('?') => match (chars.get(i + 2), chars.get(i + 3)) {
                (Some('=' | '!'), _) | (Some('<'), Some('=' | '!')) => {
                    return refuse("look-around");
                }
                (Some('>'), _) => return refuse("an atomic group"),
                _ => {}
            },
            '*' | '+' | '?' | '}' if !class && next == Some('+') => {
                return refuse("a possessive quantifier");
            }
            _ => {}
        }
        i += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_only_regular_expressions_are_refused() {
        for ok in ["a.*b", "[+*]+", "(?i)x", "(?:a|b){2}", "\\d+", "[(?=]"] {
            assert!(check_regex(ok, Pos::default()).is_ok(), "{ok}");
        }
        for no in ["(?=a)", "(?<!a)b", "(a)\\1", "a++", "(?>a)", "\\Qa\\E"] {
            assert!(check_regex(no, Pos::default()).is_err(), "{no}");
        }
    }
}
