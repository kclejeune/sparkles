//! Jena rule builtins (`org.apache.jena.reasoner.rulesys.builtins`).

use crate::budget::BudgetFailure;
use crate::engine::{Eval, Slot};
use crate::terms::{Kind, Terms};
use oxrdf::{Literal, NamedNode, Term};
use sparkles_core::sparql::value::{self, NumOp, Value};
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BuiltinKind {
    Equal,
    NotEqual,
    LessThan,
    GreaterThan,
    Le,
    Ge,
    Sum,
    Difference,
    Product,
    Quotient,
    Min,
    Max,
    AddOne,
    StrConcat,
    UriConcat,
    Regex,
    IsLiteral,
    NotLiteral,
    IsBNode,
    NotBNode,
    IsDType,
    NotDType,
    /// Sparkles: the literal's value is in the value space of the datatype, as OWL 2 QL's
    /// data existentials read it ([`crate::qlrewrite::in_value_space`]), which the
    /// rewritten query's datatype filter tests too
    InValueSpace,
    IsFunctor,
    NotFunctor,
    NoValue,
    MakeTemp,
    MakeSkolem,
    Now,
    ListMember,
    ListContains,
    ListNotContains,
    ListLength,
    ListEntry,
    ListForAll,
    /// Sparkles: the Simple Features type (`sf:Polygon`, …) a geometry literal declares
    GeoSfType,
    /// Sparkles: the GML type (`gml:Polygon`, …) of a `geo:gmlLiteral`'s root element
    GeoGmlType,
    /// Sparkles (item 518): `canonicalValue(?l, ?c)` binds `?c` to the canonical literal of
    /// the OWL 2 data value of literal `?l` when that is another term, which is `dt-eq`
    /// with `eq-rep-o` for one value: see [`crate::datavalue::canonical`]
    CanonicalValue,
    SwrlNamed,
    SwrlValue,
    SwrlTest,
    SwrlFunction,
    /// Item 839: `(?h, key, c1 … cn)` binds or checks the columns of the tail with handle
    /// `?h` of the relation with that key. A lowered relation atom of arity 3 or more.
    RelTail,
    /// Item 839: `(?h, key, c1 … cn)` binds `?h` to the handle of the tail `c1 … cn`,
    /// interning it. The head of a relation of arity 3 or more.
    RelTuple,
    /// Item 839: a negated atom, true when no fact before the iteration's end matches.
    /// Its arguments are `(s, p, o)` for a lowered atom of arity 2 or less, and
    /// `(c0, key, c1 … cn)` for one of arity 3 or more.
    RelAbsent,
}

use BuiltinKind::*;

impl BuiltinKind {
    /// The builtin's name in rule text, the first of its names, and for a builtin no rule
    /// text names, such as a lowered relation atom's, a name of its own.
    pub fn rule_name(self) -> &'static str {
        match self {
            Equal => "equal",
            NotEqual => "notEqual",
            LessThan => "lessThan",
            GreaterThan => "greaterThan",
            Le => "le",
            Ge => "ge",
            Sum => "sum",
            Difference => "difference",
            Product => "product",
            Quotient => "quotient",
            Min => "min",
            Max => "max",
            AddOne => "addOne",
            StrConcat => "strConcat",
            UriConcat => "uriConcat",
            Regex => "regex",
            IsLiteral => "isLiteral",
            NotLiteral => "notLiteral",
            IsBNode => "isBNode",
            NotBNode => "notBNode",
            IsDType => "isDType",
            NotDType => "notDType",
            InValueSpace => "inValueSpace",
            IsFunctor => "isFunctor",
            NotFunctor => "notFunctor",
            NoValue => "noValue",
            MakeTemp => "makeTemp",
            MakeSkolem => "makeInstance",
            Now => "now",
            ListMember => "listMember",
            ListContains => "listContains",
            ListNotContains => "listNotContains",
            ListLength => "listLength",
            ListEntry => "listEntry",
            ListForAll => "listForAll",
            GeoSfType => "geoSfType",
            GeoGmlType => "geoGmlType",
            CanonicalValue => "canonicalValue",
            SwrlNamed => "swrlNamed",
            SwrlValue => "swrlValue",
            SwrlTest => "swrlTest",
            SwrlFunction => "swrlFunction",
            _ => "builtin",
        }
    }

    pub fn from_name(name: &str) -> Option<BuiltinKind> {
        Some(match name {
            "equal" => Equal,
            "notEqual" => NotEqual,
            "lessThan" => LessThan,
            "greaterThan" => GreaterThan,
            "le" => Le,
            "ge" => Ge,
            "sum" => Sum,
            "difference" => Difference,
            "product" => Product,
            "quotient" => Quotient,
            "min" => Min,
            "max" => Max,
            "addOne" => AddOne,
            "strConcat" => StrConcat,
            "uriConcat" => UriConcat,
            "regex" => Regex,
            "isLiteral" => IsLiteral,
            "notLiteral" => NotLiteral,
            "isBNode" => IsBNode,
            "notBNode" => NotBNode,
            "isDType" => IsDType,
            "notDType" => NotDType,
            "inValueSpace" => InValueSpace,
            "isFunctor" => IsFunctor,
            "notFunctor" => NotFunctor,
            "noValue" => NoValue,
            "makeTemp" => MakeTemp,
            "makeInstance" => MakeSkolem,
            "makeSkolem" => MakeSkolem,
            "now" => Now,
            "listMember" => ListMember,
            "listContains" => ListContains,
            "listNotContains" => ListNotContains,
            "listLength" => ListLength,
            "listEntry" => ListEntry,
            "listForAll" => ListForAll,
            "geoSfType" => GeoSfType,
            "geoGmlType" => GeoGmlType,
            "canonicalValue" => CanonicalValue,
            "swrlNamed" => SwrlNamed,
            "swrlValue" => SwrlValue,
            "swrlTest" => SwrlTest,
            "swrlFunction" => SwrlFunction,
            _ => return None,
        })
    }

    pub fn accepts_arity(self, n: usize) -> bool {
        match self {
            Equal | NotEqual | LessThan | GreaterThan | Le | Ge | IsDType | NotDType
            | InValueSpace | ListMember | ListContains | ListNotContains | ListLength | AddOne
            | GeoSfType | GeoGmlType | CanonicalValue => n == 2,
            Sum | Difference | Product | Quotient | Min | Max | ListEntry | ListForAll => n == 3,
            IsLiteral | NotLiteral | IsBNode | NotBNode | IsFunctor | NotFunctor | Now => n == 1,
            NoValue => n == 2 || n == 3,
            StrConcat | UriConcat | MakeTemp | MakeSkolem => n >= 1,
            Regex => n >= 2,
            RelTail | RelTuple => n >= 4,
            RelAbsent => n >= 3,
            SwrlNamed => n == 1,
            SwrlValue => n == 2,
            SwrlTest | SwrlFunction => (3..=129).contains(&n),
        }
    }

    pub fn input_positions(self, n: usize) -> Vec<usize> {
        match self {
            Sum | Difference | Product | Quotient | Min | Max => vec![0, 1],
            AddOne | ListMember | ListLength | GeoSfType | GeoGmlType | CanonicalValue => {
                vec![0]
            }
            ListEntry => vec![0, 1],
            StrConcat | UriConcat => (0..n.saturating_sub(1)).collect(),
            Regex => vec![0, 1],
            MakeTemp | Now => vec![],
            MakeSkolem => (1..n).collect(),
            SwrlFunction => (0..n).filter(|&i| i != 1).collect(),
            RelTail => vec![0, 1],
            RelTuple => (1..n).collect(),
            _ => (0..n).collect(),
        }
    }

    pub fn output_positions(self, n: usize) -> Vec<usize> {
        match self {
            Sum | Difference | Product | Quotient | Min | Max | ListEntry => vec![2],
            AddOne | ListMember | ListLength | GeoSfType | GeoGmlType | CanonicalValue => {
                vec![1]
            }
            StrConcat | UriConcat => vec![n - 1],
            Regex => (2..n).collect(),
            MakeTemp => (0..n).collect(),
            MakeSkolem | Now | RelTuple => vec![0],
            SwrlFunction => vec![1],
            RelTail => (2..n).collect(),
            _ => vec![],
        }
    }
}

/// Builtins allowed in heads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum HeadAction {
    /// `listMapAsSubject(?list, ?p, ?o)`: assert `(m ?p ?o)` for each member m
    ListMapAsSubject,
    /// `listMapAsObject(?s, ?p, ?list)`: assert `(?s ?p m)` for each member m
    ListMapAsObject,
}

impl HeadAction {
    /// `Some(Ok)` = supported, `Some(Err)` = known but ignored (no effect on
    /// materialization, or non-monotonic), `None` = unknown.
    pub fn from_name(name: &str) -> Option<Result<HeadAction, ()>> {
        Some(match name {
            "listMapAsSubject" => Ok(HeadAction::ListMapAsSubject),
            "listMapAsObject" => Ok(HeadAction::ListMapAsObject),
            "print" | "drop" | "remove" | "hide" | "table" | "tableAll" => Err(()),
            _ => return None,
        })
    }
}

pub(crate) fn head_action(ev: &mut Eval<'_>, action: HeadAction, vals: &[u64]) {
    match action {
        HeadAction::ListMapAsSubject => {
            if let Some(ms) = ev.list(vals[0]) {
                for &m in ms.iter() {
                    if !ev.push_out([m, vals[1], vals[2]]) {
                        return;
                    }
                }
            }
        }
        HeadAction::ListMapAsObject => {
            if let Some(ms) = ev.list(vals[2]) {
                for &m in ms.iter() {
                    if !ev.push_out([vals[0], vals[1], m]) {
                        return;
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------------ helpers ----

/// Jena `equal`: same term, or equal values for comparable literals.
pub(crate) fn same_value(t: &Terms, a: u64, b: u64) -> bool {
    if a == b {
        return true;
    }
    if a == 0 || b == 0 || t.kind(a) != Kind::Literal || t.kind(b) != Kind::Literal {
        return false;
    }
    match (t.value(a), t.value(b)) {
        (Some(x), Some(y)) => value::equals(&x, &y).unwrap_or(false),
        _ => false,
    }
}

fn compare(t: &Terms, a: u64, b: u64) -> Option<Ordering> {
    if t.kind(a) != Kind::Literal || t.kind(b) != Kind::Literal {
        return None;
    }
    value::compare(&t.value(a)?, &t.value(b)?).ok().flatten()
}

fn num(t: &Terms, a: u64) -> Option<Value> {
    if t.kind(a) != Kind::Literal {
        return None;
    }
    t.value(a).filter(|v| v.is_numeric())
}

/// The id of the result of an arithmetic builtin, `Ok(None)` when there is none, or the
/// error when a new term does not fit the run's memory.
fn arith(t: &Terms, kind: BuiltinKind, a: u64, b: u64) -> Result<Option<u64>, BudgetFailure> {
    let Some(r) = arith_value(t, kind, a, b) else {
        return Ok(None);
    };
    t.try_id_for(&r.to_term()).map(Some)
}

fn arith_value(t: &Terms, kind: BuiltinKind, a: u64, b: u64) -> Option<Value> {
    let (x, y) = (num(t, a)?, num(t, b)?);
    let r = match (kind, &x, &y) {
        // Jena: long division for integers
        (Quotient, Value::Integer(i), Value::Integer(j)) => {
            i.checked_div(*j).map(Value::Integer).or_else(|| {
                if i64::from(*j) == 0 {
                    return None;
                }
                let a = sparkles_core::sparql::bignum::BigInt::from_i64(i64::from(*i));
                let b = sparkles_core::sparql::bignum::BigInt::from_i64(i64::from(*j));
                a.checked_div_rem(&b).map(|(q, _)| Value::from_bigint(q))
            })?
        }
        (
            Quotient,
            Value::Integer(_) | Value::BigInteger(_),
            Value::Integer(_) | Value::BigInteger(_),
        ) => {
            let to_bi = |v: &Value| match v {
                Value::Integer(i) => sparkles_core::sparql::bignum::BigInt::from_i64(i64::from(*i)),
                Value::BigInteger(i) => (**i).clone(),
                _ => unreachable!(),
            };
            let (q, _) = to_bi(&x).checked_div_rem(&to_bi(&y))?;
            Value::from_bigint(q)
        }
        _ => {
            let op = match kind {
                Sum => NumOp::Add,
                Difference => NumOp::Sub,
                Product => NumOp::Mul,
                Quotient => NumOp::Div,
                _ => return None,
            };
            value::arith(op, &x, &y).ok()?
        }
    };
    if let Value::Double(d) = &r
        && !f64::from(*d).is_finite()
    {
        return None;
    }
    Some(r)
}

fn is_dtype(t: &Terms, v: u64, dt: u64) -> anyhow::Result<bool> {
    if t.kind(v) != Kind::Literal || t.kind(dt) != Kind::Iri {
        return Ok(false);
    }
    let budget = t.budget();
    let (value, mut held) = t.term_admitted(v, &budget)?;
    let (datatype, _datatype_held) = t.term_admitted(dt, &budget)?;
    let (Some(Term::Literal(l)), Some(Term::NamedNode(d))) = (value, datatype) else {
        return Ok(false);
    };
    held.try_grow(crate::datavalue::canonical_scratch(&l))?;
    // dt-type2 for the datatypes whose value spaces the data values decide
    if let Some(member) = crate::datavalue::has_type(&l, &d) {
        return Ok(member);
    }
    if crate::diagnostics::decidable_range(d.as_str())
        && crate::diagnostics::decidable_range(l.datatype().as_str())
    {
        return Ok(false);
    }
    let d = d.as_str();
    if d == "http://www.w3.org/2000/01/rdf-schema#Literal" || l.datatype().as_str() == d {
        return Ok(true);
    }
    if l.language().is_some() {
        return Ok(d == "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString");
    }
    // Either conversion can produce Value::Other, which owns its datatype
    // IRI in addition to the lexical bytes covered by canonical_scratch.
    held.try_grow(l.datatype().as_str().len())?;
    held.try_grow(d.len())?;
    // Both conversions check the lexical form and derived integer bounds.
    let src = Value::from_literal(&l);
    let target = Value::from_typed(l.value(), d);
    Ok(matches!(
        (&src, &target),
        (
            Value::Integer(_) | Value::BigInteger(_),
            Value::Integer(_) | Value::BigInteger(_) | Value::Decimal(_) | Value::BigDecimal(_)
        ) | (
            Value::Decimal(_) | Value::BigDecimal(_),
            Value::Decimal(_) | Value::BigDecimal(_)
        )
    ))
}

/// The id of the canonical literal of the data value of `v` (see
/// [`crate::datavalue::canonical`]), `Ok(None)` when `v` is not a literal with a value or
/// is its own canonical literal, or the error when the decoded literal, the scratch of its
/// canonicalization or a new term does not fit the run's memory. The literal is decoded
/// under the run's budget, and the canonicalization's scratch is admitted to it before
/// any of it is allocated, so a large stored literal is refused within `max_memory`.
pub(crate) fn canonical_id(t: &Terms, v: u64) -> Result<Option<u64>, BudgetFailure> {
    use sparkles_core::id::{Id, Tag};
    // inline integers, doubles and booleans are canonical by construction
    if matches!(Id(v).tag(), Tag::Int | Tag::Double | Tag::Bool) || t.kind(v) != Kind::Literal {
        return Ok(None);
    }
    let budget = t.budget();
    let (term, mut held) = match t.term_admitted(v, &budget) {
        Ok(decoded) => decoded,
        // a key that does not decode has no value; a refusal stops the run
        Err(e) => return BudgetFailure::from_anyhow(&e).map_or(Ok(None), Err),
    };
    let Some(Term::Literal(l)) = term else {
        return Ok(None);
    };
    held.try_grow(crate::datavalue::canonical_scratch(&l))?;
    let canonical = crate::datavalue::canonical(&l);
    match canonical {
        Some(c) if c != l => {
            let id = t.try_id_for(&Term::Literal(c))?;
            Ok((id != v).then_some(id))
        }
        _ => Ok(None),
    }
}

fn string_id(t: &Terms, s: String) -> Result<u64, BudgetFailure> {
    t.try_id_for(&Term::Literal(Literal::new_simple_literal(s)))
}

/// Run `f`, and on an error that the run's memory is exceeded, stop the evaluation with
/// it: a builtin that cannot make its result does not fail as if it had none.
macro_rules! charged {
    ($ev:expr, $e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => {
                $ev.fail(e);
                return;
            }
        }
    };
}

// --------------------------------------------------------------- evaluation ----

/// Evaluate builtin `j` at plan step `k`, continuing the plan for each solution.
pub(crate) fn eval(ev: &mut Eval<'_>, j: usize, k: usize, b: &mut [u64]) {
    let rule = ev.rule;
    let bi = &rule.builtins[j];
    let t = ev.terms;
    let a = |i: usize| ev.val(bi.args[i], b);
    let pass = match bi.kind {
        SwrlNamed => {
            let id = a(0);
            let mut named = t.kind(id) == Kind::Iri;
            if !named && let Some(members) = ev.g.equiv().and_then(|e| e.members(id)) {
                for &member in members {
                    if let Err(e) = ev.check_builtin() {
                        ev.fail_builtin(e);
                        return;
                    }
                    if t.kind(member) == Kind::Iri {
                        named = true;
                        break;
                    }
                }
            }
            named
        }
        SwrlValue => {
            let (x, y) = (a(0), a(1));
            if t.kind(x) != Kind::Literal || t.kind(y) != Kind::Literal {
                return;
            }
            match crate::swrl::same_value(t, x, y) {
                Ok(equal) => equal,
                Err(e) => {
                    ev.fail_builtin(e);
                    return;
                }
            }
        }
        SwrlTest | SwrlFunction => {
            use crate::swrl::Outcome;
            match crate::swrl::evaluate(ev, &bi.args, b, bi.kind == SwrlFunction) {
                Ok(Outcome::Test(pass)) => pass,
                Ok(Outcome::Bind(id)) if bi.kind == SwrlFunction => {
                    ev.bind_term_and_continue(bi.args[1], id, k, b);
                    return;
                }
                Ok(_) => {
                    ev.fail_builtin(anyhow::anyhow!("invalid SWRL result"));
                    return;
                }
                Err(e) => {
                    ev.fail_builtin(e);
                    return;
                }
            }
        }
        Equal => same_value(t, a(0), a(1)),
        NotEqual => {
            let (x, y) = (a(0), a(1));
            !same_value(t, x, y) || (x == y && bi.args[0] != bi.args[1] && ev.g.equiv_plural(x))
        }
        LessThan => compare(t, a(0), a(1)) == Some(Ordering::Less),
        GreaterThan => compare(t, a(0), a(1)) == Some(Ordering::Greater),
        Le => matches!(
            compare(t, a(0), a(1)),
            Some(Ordering::Less | Ordering::Equal)
        ),
        Ge => matches!(
            compare(t, a(0), a(1)),
            Some(Ordering::Greater | Ordering::Equal)
        ),
        IsLiteral => t.kind(a(0)) == Kind::Literal,
        NotLiteral => t.kind(a(0)) != Kind::Literal,
        IsBNode => t.kind(a(0)) == Kind::BNode,
        NotBNode => t.kind(a(0)) != Kind::BNode,
        IsFunctor => false,
        NotFunctor => true,
        IsDType | NotDType => {
            let (v, dt) = (a(0), a(1));
            let members = match bi.args[1] {
                Slot::Var(_) => ev.g.equiv().and_then(|eq| eq.members(dt)),
                _ => None,
            };
            let mut pass = false;
            for &d in members.unwrap_or(std::slice::from_ref(&dt)) {
                match ev.check_builtin().and_then(|()| is_dtype(t, v, d)) {
                    Ok(found) if found == (bi.kind == IsDType) => {
                        pass = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        ev.fail_builtin(e);
                        return;
                    }
                }
            }
            pass
        }
        InValueSpace => {
            let (v, dt) = (a(0), a(1));
            t.kind(v) == Kind::Literal
                && matches!(
                    (t.term(v), t.term(dt)),
                    (Some(Term::Literal(l)), Some(Term::NamedNode(d)))
                        if crate::qlrewrite::in_value_space(&l, d.as_str())
                )
        }
        NoValue => {
            let opt = |i: usize| bi.args.get(i).map(|s| ev.val(*s, b)).filter(|&v| v != 0);
            let (s, p, o) = (opt(0), opt(1), opt(2));
            ev.absent(s, p, o)
        }
        RelAbsent => {
            let opt = |i: usize| Some(ev.val(bi.args[i], b)).filter(|&v| v != 0);
            if bi.args.len() == 3 {
                ev.absent(opt(0), opt(1), opt(2))
            } else if bi.args[2..].contains(&Slot::Any) {
                // a tail with a wildcard: every fact of the relation is checked
                let key = a(1);
                let cols: smallvec::SmallVec<[u64; 8]> = (2..bi.args.len()).map(a).collect();
                !ev.tail_exists(opt(0), key, &cols)
            } else {
                let key = a(1);
                let cols: smallvec::SmallVec<[u64; 8]> = (2..bi.args.len()).map(a).collect();
                match t.find_tail(key, &cols) {
                    None => true,
                    Some(h) => ev.absent(opt(0), Some(key), Some(h)),
                }
            }
        }
        ListContains | ListNotContains => {
            let (l, x) = (a(0), a(1));
            let found = ev
                .list(l)
                .is_some_and(|ms| ms.iter().any(|&m| same_value(t, m, x)));
            if ev.stopped() {
                // the list could not be read, which says nothing about its members
                return;
            }
            found == (bi.kind == ListContains)
        }
        ListForAll => {
            let (l, s, p) = (a(0), a(1), a(2));
            let Some(ms) = ev.list(l) else {
                return;
            };
            for &m in ms.iter() {
                if !ev.holds(&[s, p, m]) {
                    return;
                }
            }
            if ev.collecting() {
                // the facts read are part of the instance's body
                let n = ev.implicit.len();
                ev.implicit.extend(ms.iter().map(|&m| [s, p, m]));
                ev.run(k + 1, b, None);
                ev.implicit.truncate(n);
                return;
            }
            true
        }
        // ---- binders / generators
        Sum | Difference | Product | Quotient => {
            let (x, y) = (a(0), a(1));
            if let Some(r) = charged!(ev, arith(t, bi.kind, x, y)) {
                ev.bind_and_continue(bi.args[2], r, k, b);
            }
            return;
        }
        Min | Max => {
            let (x, y) = (a(0), a(1));
            if num(t, x).is_some() && num(t, y).is_some() {
                let ord = compare(t, x, y);
                let r = match (bi.kind, ord) {
                    (Min, Some(Ordering::Greater)) | (Max, Some(Ordering::Less)) => y,
                    (_, Some(_)) => x,
                    (_, None) => return,
                };
                ev.bind_and_continue(bi.args[2], r, k, b);
            }
            return;
        }
        CanonicalValue => {
            // a bound output matches the canonical term alone, not another term with the
            // same SPARQL value, which the builtin's output never is
            if let Some(c) = charged!(ev, canonical_id(t, a(0))) {
                ev.bind_term_and_continue(bi.args[1], c, k, b);
            }
            return;
        }
        AddOne => {
            let one = sparkles_core::id::Id::from_i64(1).unwrap().0;
            let x = a(0);
            if let Some(r) = charged!(ev, arith(t, Sum, x, one)) {
                ev.bind_and_continue(bi.args[1], r, k, b);
            }
            return;
        }
        StrConcat | UriConcat => {
            let n = bi.args.len();
            let ids: Vec<u64> = (0..n - 1).map(a).collect();
            // the lexical forms read, then the result and its key, charged before they
            // are made
            let mut held = crate::budget::Held::new(&t.budget());
            let mut parts = Vec::with_capacity(ids.len());
            for id in ids {
                let Some(x) = t.lexical(id) else { return };
                charged!(ev, held.grow(x.len()));
                charged!(ev, t.budget().check());
                parts.push(x);
            }
            let len: usize = parts.iter().map(String::len).sum();
            charged!(ev, held.try_grow(2 * len));
            let mut s = String::with_capacity(len);
            for x in parts {
                s.push_str(&x);
            }
            let r = if bi.kind == StrConcat {
                charged!(ev, string_id(t, s))
            } else {
                match NamedNode::new(s) {
                    Ok(n) => charged!(ev, t.try_id_for(&Term::NamedNode(n))),
                    Err(_) => return,
                }
            };
            drop(held);
            ev.bind_and_continue(bi.args[n - 1], r, k, b);
            return;
        }
        Regex => {
            let (x, p) = (a(0), a(1));
            let Some(text) = t.lexical(x) else { return };
            let mut held = crate::budget::Held::new(&t.budget());
            charged!(ev, held.grow(text.len()));
            charged!(ev, t.budget().check());
            let re = match &bi.regex {
                Some(r) => r.clone(),
                None => {
                    let Some(p) = t.lexical(p) else { return };
                    match charged!(ev, t.try_regex(&p)) {
                        Some(r) => r,
                        None => return,
                    }
                }
            };
            let Some(caps) = re.captures(&text) else {
                return;
            };
            let mut groups: Vec<u64> = Vec::with_capacity(bi.args.len());
            for g in 1..bi.args.len() - 1 {
                let s = caps
                    .get(g)
                    .map_or(String::new(), |m| m.as_str().to_string());
                groups.push(charged!(ev, string_id(t, s)));
            }
            drop(held);
            bind_all(ev, &bi.args[2..], &groups, k, b);
            return;
        }
        MakeTemp => {
            let mut vals: Vec<u64> = Vec::with_capacity(bi.args.len());
            for output in 0..bi.args.len() {
                vals.push(charged!(
                    ev,
                    t.analysis_witness(rule, j, output, b, None)
                        .unwrap_or_else(|| t.try_fresh_bnode())
                ));
            }
            bind_all(ev, &bi.args, &vals, k, b);
            return;
        }
        RelTail => {
            let (h, key) = (a(0), a(1));
            let Some((k2, cols)) = t.tail(h) else {
                return;
            };
            if k2 != key {
                return;
            }
            let vals: smallvec::SmallVec<[u64; 8]> = cols.collect();
            if vals.len() + 2 != bi.args.len() {
                return;
            }
            bind_exact(ev, &bi.args[2..], &vals, k, b);
            return;
        }
        RelTuple => {
            let key = a(1);
            let cols: smallvec::SmallVec<[u64; 8]> = (2..bi.args.len()).map(a).collect();
            // only a derivation makes a tail: a search over the facts there are finds
            // none whose tail is not interned, and never grows the terms
            let h = if matches!(ev.mode, crate::engine::Mode::New) {
                charged!(ev, t.try_tail(key, &cols))
            } else {
                match t.find_tail(key, &cols) {
                    Some(h) => h,
                    None => return,
                }
            };
            ev.bind_and_continue(bi.args[0], h, k, b);
            return;
        }
        MakeSkolem => {
            let inputs: Vec<u64> = (1..bi.args.len()).map(a).collect();
            let v = charged!(
                ev,
                t.analysis_witness(rule, j, 0, b, Some(&inputs))
                    .unwrap_or_else(|| t.try_skolem(&inputs))
            );
            ev.bind_and_continue(bi.args[0], v, k, b);
            return;
        }
        Now => {
            ev.bind_and_continue(bi.args[0], t.now, k, b);
            return;
        }
        ListMember => {
            let l = a(0);
            let Some(ms) = ev.list(l) else {
                return;
            };
            let mut seen = rustc_hash::FxHashSet::default();
            for &m in ms.iter() {
                if ev.stopped() {
                    return;
                }
                let m = ev.g.equiv_rep(m);
                if seen.insert(m) {
                    ev.bind_and_continue(bi.args[1], m, k, b);
                }
            }
            return;
        }
        ListLength => {
            let l = a(0);
            let Some(ms) = ev.list(l) else {
                return;
            };
            let n = sparkles_core::id::Id::from_i64(ms.len() as i64).unwrap().0;
            ev.bind_and_continue(bi.args[1], n, k, b);
            return;
        }
        GeoSfType | GeoGmlType => {
            let Some(Term::Literal(l)) = t.term(a(0)) else {
                return;
            };
            let (lex, dt) = (l.value(), l.datatype().as_str());
            let iri = if bi.kind == GeoSfType {
                sparkles_core::geo::types::sf_type(lex, dt)
                    .map(|n| format!("{}{n}", sparkles_core::geo::vocab::SF))
            } else {
                sparkles_core::geo::types::gml_type(lex, dt)
                    .map(|n| format!("{}{n}", sparkles_core::geo::types::GML_ONT))
            };
            if let Some(iri) = iri {
                let v = charged!(
                    ev,
                    t.try_id_for(&Term::NamedNode(NamedNode::new_unchecked(iri)))
                );
                ev.bind_and_continue(bi.args[1], v, k, b);
            }
            return;
        }
        ListEntry => {
            let Some(Value::Integer(i)) = num(t, a(1)) else {
                return;
            };
            let i: i64 = i.into();
            let l = a(0);
            let Some(ms) = ev.list(l) else {
                return;
            };
            if let Some(&m) = usize::try_from(i).ok().and_then(|i| ms.get(i)) {
                ev.bind_and_continue(bi.args[2], m, k, b);
            }
            return;
        }
    };
    if pass {
        ev.run(k + 1, b, None);
    }
}

/// Bind each of `slots` to its value, or check it by id when it is bound, as an atom
/// matches a fact, and continue the plan.
fn bind_exact(ev: &mut Eval<'_>, slots: &[Slot], vals: &[u64], k: usize, b: &mut [u64]) {
    let mut newly: smallvec::SmallVec<[usize; 8]> = smallvec::SmallVec::new();
    let mut ok = true;
    for (s, &v) in slots.iter().zip(vals) {
        match *s {
            Slot::Var(x) if b[x] == 0 => {
                b[x] = v;
                newly.push(x);
            }
            Slot::Var(x) => ok = b[x] == v,
            Slot::Const(c) => ok = c == v,
            Slot::Any => {}
        }
        if !ok {
            break;
        }
    }
    if ok {
        ev.run(k + 1, b, None);
    }
    for x in newly {
        b[x] = 0;
    }
}

/// Bind several output slots at once, then continue. A bound slot is checked by value,
/// so an equal value with another id also matches.
fn bind_all(ev: &mut Eval<'_>, slots: &[Slot], vals: &[u64], k: usize, b: &mut [u64]) {
    let mut newly = Vec::new();
    let mut ok = true;
    for (s, &v) in slots.iter().zip(vals) {
        match *s {
            Slot::Var(x) if b[x] == 0 => {
                b[x] = v;
                newly.push(x);
            }
            Slot::Any => {}
            s => {
                let cur = ev.val(s, b);
                if cur != v && !same_value(ev.terms, cur, v) {
                    ok = false;
                    break;
                }
            }
        }
    }
    if ok {
        ev.run(k + 1, b, None);
    }
    for x in newly {
        b[x] = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxrdf::vocab::xsd;

    #[test]
    fn is_dtype_charges_unknown_source_iri_before_fallback() {
        use crate::budget::{Budget, Held};

        let store = sparkles_core::store::Store::in_memory(Default::default());
        let budget = Budget::new(Some(8 << 20));
        let terms = Terms::new_in(store.snapshot(), &budget).unwrap();
        let source = NamedNode::new_unchecked(format!("urn:custom:{}", "x".repeat(256 * 1024)));
        let value = terms
            .try_id_for(&Term::Literal(Literal::new_typed_literal("1", source)))
            .unwrap();
        let target = terms.try_id_for(&xsd::INTEGER.into()).unwrap();
        assert!(!is_dtype(&terms, value, target).unwrap());

        // Both decoded terms fit, but a second copy of the source IRI does not.
        let _pressure = Held::try_new_exact(&budget, budget.available() - 320 * 1024).unwrap();
        let before = budget.used();
        {
            let _value = terms.term_admitted(value, &budget).unwrap();
            let _target = terms.term_admitted(target, &budget).unwrap();
        }
        let error = is_dtype(&terms, value, target).unwrap_err();
        assert!(BudgetFailure::from_anyhow(&error).is_some(), "{error:#}");
        assert_eq!(budget.used(), before);
    }

    #[test]
    fn is_dtype_checks_derived_integer_bounds_beyond_i128() {
        let store = sparkles_core::store::Store::in_memory(Default::default());
        let t = Terms::new(store.snapshot());
        let dt = |iri: &str| {
            t.try_id_for(&Term::NamedNode(NamedNode::new_unchecked(iri)))
                .unwrap()
        };
        let int_lit = |lex: &str| {
            t.try_id_for(&Term::Literal(Literal::new_typed_literal(
                lex,
                xsd::INTEGER,
            )))
            .unwrap()
        };
        let pos_huge = int_lit("10000000000000000000000000000000000000000");
        let neg_huge = int_lit("-10000000000000000000000000000000000000000");

        let pos_int = dt("http://www.w3.org/2001/XMLSchema#positiveInteger");
        let non_neg = dt("http://www.w3.org/2001/XMLSchema#nonNegativeInteger");
        let neg_int = dt("http://www.w3.org/2001/XMLSchema#negativeInteger");
        let non_pos = dt("http://www.w3.org/2001/XMLSchema#nonPositiveInteger");
        let long_dt = dt("http://www.w3.org/2001/XMLSchema#long");
        let ulong_dt = dt("http://www.w3.org/2001/XMLSchema#unsignedLong");
        let dec_dt = dt(xsd::DECIMAL.as_str());

        let matches = |v, d| is_dtype(&t, v, d).unwrap();
        assert!(matches(pos_huge, pos_int));
        assert!(matches(pos_huge, non_neg));
        assert!(matches(pos_huge, dec_dt));
        assert!(!matches(pos_huge, neg_int));
        assert!(!matches(pos_huge, non_pos));
        assert!(!matches(pos_huge, long_dt));
        assert!(!matches(pos_huge, ulong_dt));

        assert!(matches(neg_huge, neg_int));
        assert!(matches(neg_huge, non_pos));
        assert!(matches(neg_huge, dec_dt));
        assert!(!matches(neg_huge, pos_int));
        assert!(!matches(neg_huge, non_neg));
        assert!(!matches(neg_huge, long_dt));
        assert!(!matches(neg_huge, ulong_dt));
    }
}
