//! The engine half of the Cypher view (spec F01 §4): the operators whose meaning differs
//! from SPARQL's (`spk:cypher…`), the aggregates that skip null (`spk:collect` and
//! `spk:cypher…`), and the private list literal `spk:list`.
//!
//! The compiler in `sparkles-cypher` emits these only where it cannot prove that the plain
//! SPARQL operator has the same answer. Every function propagates null, which is an
//! expression error here, unless its comment says otherwise.

use super::aggext::{Arq, StatAcc};
use super::ctx::{Charge, Ctx};
use super::expr::{ChargedVal, Val, finish_charged_string};
use super::value::{
    EvalResult, Num, NumOp, TypeError, Value, arith, as_duration, compare, duration_order_key,
    equals, order_cmp, temporal_instant,
};
use crate::error::Result;
use crate::id::Id;
use oxrdf::Term;
use oxsdatatypes::Double;
use std::cmp::Ordering;
use std::fmt::Write;
use std::str::FromStr;
use std::sync::Arc;

/// The IRI of the aggregate that `collect()` compiles to.
pub const COLLECT: &str = "urn:x-sparkles:collect";
/// `stDev()`: the sample standard deviation, null skipped and `0.0` below two values.
pub const STDEV: &str = "urn:x-sparkles:cypherStDev";
/// `stDevP()`: the population standard deviation, null skipped and `0.0` over no rows.
pub const STDEVP: &str = "urn:x-sparkles:cypherStDevP";
/// `min()` by Cypher's order of types, null skipped.
pub const MIN: &str = "urn:x-sparkles:cypherMin";
/// `max()` by Cypher's order of types, null skipped.
pub const MAX: &str = "urn:x-sparkles:cypherMax";

/// The Cypher aggregates.
pub const AGGREGATES: &[&str] = &[COLLECT, STDEV, STDEVP, MIN, MAX];

/// The datatype of a list value. Its lexical form is the list's terms in N-Triples
/// syntax, separated by one space and enclosed in square brackets. The element `null`
/// stands for null.
pub const LIST: &str = "urn:x-sparkles:list";

/// The local names of the Cypher functions in the `spk:` namespace.
pub const FUNCTIONS: &[&str] = &[
    "cypherAdd",
    "cypherDiv",
    "cypherEq",
    "cypherIn",
    "cypherBound",
    "cypherBool",
    "cypherRank",
    "cypherOrder",
    "cypherKey",
    "cypherSize",
    "cypherStr",
    "cypherToString",
    "cypherToInteger",
    "cypherToFloat",
    "cypherToBoolean",
    "cypherSubstring",
    "cypherRight",
    "cypherReplace",
    "cypherReverse",
    "cypherSign",
    "cypherElementId",
    "cypherList",
    "cypherPath",
    "cypherNodes",
    "cypherRels",
    "cypherLength",
];

/// An evaluated argument with the live charge of its payload.
type Arg<'c> = (Value, Option<Charge<'c>>);

// --------------------------------------------------------------------- lists ------

/// The elements of a list's lexical form, each as the text of one term or `null`, or
/// `None` when the text is no list.
pub fn list_items(lex: &str) -> Option<Vec<&str>> {
    Items::new(lex)?.collect()
}

/// The elements of a list one at a time. An element is `None` where the text is no list,
/// which ends the list.
struct Items<'a> {
    body: &'a str,
    at: usize,
}

impl<'a> Items<'a> {
    fn new(lex: &'a str) -> Option<Items<'a>> {
        let body = lex.strip_prefix('[')?.strip_suffix(']')?;
        Some(Items { body, at: 0 })
    }

    /// The end of the element that starts at the cursor.
    fn end(&self) -> Option<usize> {
        let bytes = self.body.as_bytes();
        let (mut i, mut depth) = (self.at, 0u32);
        while i < bytes.len() {
            match bytes[i] {
                b'"' => {
                    i += 1;
                    while i < bytes.len() && bytes[i] != b'"' {
                        i += if bytes[i] == b'\\' { 2 } else { 1 };
                    }
                }
                b'<' if bytes[i..].starts_with(b"<<(") => {
                    depth += 1;
                    i += 2;
                }
                b'<' => {
                    while i < bytes.len() && bytes[i] != b'>' {
                        i += 1;
                    }
                }
                b')' if bytes[i..].starts_with(b")>>") => {
                    depth = depth.checked_sub(1)?;
                    i += 2;
                }
                b' ' if depth == 0 => return Some(i),
                _ => {}
            }
            i += 1;
        }
        // an open quote, IRI or triple term runs past the end
        (depth == 0 && i == bytes.len()).then_some(i)
    }
}

impl<'a> Iterator for Items<'a> {
    type Item = Option<&'a str>;

    fn next(&mut self) -> Option<Option<&'a str>> {
        while self.body.as_bytes().get(self.at) == Some(&b' ') {
            self.at += 1;
        }
        if self.at >= self.body.len() {
            return None;
        }
        let end = self.end();
        let item = end.and_then(|end| self.body.get(self.at..end));
        self.at = match item {
            Some(_) => end.unwrap_or(self.body.len()),
            None => self.body.len(),
        };
        Some(item)
    }
}

/// The value of an element, or `None` for null and for text that is no term.
fn item_value(item: &str) -> Option<Value> {
    if item == "null" {
        return None;
    }
    Term::from_str(item).ok().map(|t| Value::from_term(&t))
}

/// A walk over the elements of lists that stops with the request.
struct Walk<'c> {
    ctx: &'c Ctx,
    steps: usize,
}

impl<'c> Walk<'c> {
    fn new(ctx: &'c Ctx) -> Walk<'c> {
        Walk { ctx, steps: 0 }
    }

    /// Count an element. The error of a stopped request reaches the caller as a type
    /// error, and the next check of the query reports it.
    fn step(&mut self) -> EvalResult<()> {
        self.steps += 1;
        if self.steps.is_multiple_of(1024) {
            self.ctx.check().map_err(|_| TypeError)?;
        }
        Ok(())
    }

    /// Admit the decoding of elements of `len` bytes, which are dropped before the next
    /// ones of the same list. A term, its value, the buffers of its parser and the exact
    /// digits of a double live at once.
    fn admit(&self, held: &Charge<'c>, len: usize) -> EvalResult<()> {
        let bytes = (len as u64).saturating_mul(4).saturating_add(2048);
        refuse(self.ctx, held.cover(bytes, 0))
    }
}

fn refuse(ctx: &Ctx, r: Result<()>) -> EvalResult<()> {
    r.map_err(|e| {
        ctx.fail_memory(&e);
        TypeError
    })
}

/// Cypher's `=` of two lists: false when their lengths or two of their elements differ,
/// and otherwise null when an element is compared with null.
fn equal_lists(walk: &mut Walk<'_>, a: &str, b: &str) -> EvalResult<Option<bool>> {
    let (Some(mut x), Some(mut y)) = (Items::new(a), Items::new(b)) else {
        return Ok(Some(a == b));
    };
    let held = charged(walk.ctx, 0)?;
    let mut null = false;
    loop {
        walk.step()?;
        let (p, q) = match (x.next(), y.next()) {
            (None, None) => return Ok((!null).then_some(true)),
            (Some(Some(p)), Some(Some(q))) => (p, q),
            (None, _) | (_, None) => return Ok(Some(false)),
            _ => return Ok(Some(a == b)),
        };
        // the text of an IRI or a blank node is its identity
        if p == q && (p.starts_with("_:") || p.starts_with('<') && !p.starts_with("<<(")) {
            continue;
        }
        walk.admit(&held, p.len().saturating_add(q.len()))?;
        match (item_value(p), item_value(q)) {
            (Some(v), Some(w)) => match equal(walk, &v, &w)? {
                Some(true) => {}
                Some(false) => return Ok(Some(false)),
                None => null = true,
            },
            _ => null = true,
        }
    }
}

/// Cypher's `<` and `>` of two lists: the first elements that differ decide, and a list
/// comes after its own beginning. An error is null, for elements that do not compare and
/// for values that are no lists.
pub(super) fn compare_lists(ctx: &Ctx, a: &Value, b: &Value) -> EvalResult<Option<Ordering>> {
    lists_in_order(&mut Walk::new(ctx), a, b)
}

fn lists_in_order(walk: &mut Walk<'_>, a: &Value, b: &Value) -> EvalResult<Option<Ordering>> {
    let items = |v| list_lex(v).and_then(|l| Items::new(l)).ok_or(TypeError);
    let (mut x, mut y) = (items(a)?, items(b)?);
    let held = charged(walk.ctx, 0)?;
    loop {
        walk.step()?;
        let (p, q) = match (x.next(), y.next()) {
            (None, None) => return Ok(Some(Ordering::Equal)),
            (None, Some(_)) => return Ok(Some(Ordering::Less)),
            (Some(_), None) => return Ok(Some(Ordering::Greater)),
            (Some(p), Some(q)) => (p.ok_or(TypeError)?, q.ok_or(TypeError)?),
        };
        walk.admit(&held, p.len().saturating_add(q.len()))?;
        let p = item_value(p).ok_or(TypeError)?;
        let q = item_value(q).ok_or(TypeError)?;
        if equal(walk, &p, &q)?.ok_or(TypeError)? {
            continue;
        }
        return match compare(&p, &q) {
            Err(TypeError) => lists_in_order(walk, &p, &q),
            order => order,
        };
    }
}

/// A string whose order by code point is the order of lists in `ORDER BY`, `min()` and
/// `max()`, so that sorting decodes no element. The elements compare by the rank of their
/// types and then by value, null comes after every value, and a list comes after its own
/// beginning. Lists of equal elements have one key.
///
/// An element is the digit of its rank, or `9` for null, and its value. `0` ends a list.
/// Every value ends itself, so that no value runs into the next element.
struct OrderKey<'c> {
    walk: Walk<'c>,
    out: String,
    held: Charge<'c>,
}

fn order_key<'c>(ctx: &'c Ctx, lex: &str) -> EvalResult<OrderKey<'c>> {
    let mut key = OrderKey {
        walk: Walk::new(ctx),
        out: String::new(),
        held: charged(ctx, 0)?,
    };
    key.list(lex)?;
    Ok(key)
}

impl OrderKey<'_> {
    /// Admit `more` bytes before the buffer grows. Both buffers live while the text moves.
    fn room(&mut self, more: usize) -> EvalResult<()> {
        let (len, old) = (self.out.len(), self.out.capacity());
        let end = len.saturating_add(more);
        if end > old {
            let target = end.max(old.saturating_mul(2)).max(64);
            let ctx = self.walk.ctx;
            refuse(ctx, self.held.cover((target as u64) + old as u64, 0))?;
            self.out.reserve_exact(target - len);
            refuse(ctx, self.held.resize(self.out.capacity() as u64))?;
        }
        Ok(())
    }

    fn tag(&mut self, tag: &str) -> EvalResult<()> {
        self.room(tag.len())?;
        self.out.push_str(tag);
        Ok(())
    }

    /// Text of any length, ended by two zeros. A zero in the text is followed by a one.
    fn text(&mut self, s: &str) -> EvalResult<()> {
        let zeros = s.bytes().filter(|b| *b == 0).count();
        self.room(s.len().saturating_add(zeros).saturating_add(2))?;
        for (i, part) in s.split('\0').enumerate() {
            if i > 0 {
                self.out.push_str("\0\u{1}");
            }
            self.out.push_str(part);
        }
        self.out.push_str("\0\0");
        Ok(())
    }

    fn fixed(&mut self, x: i128) -> EvalResult<()> {
        self.room(32)?;
        let _ = write!(self.out, "{:032x}", x.cast_unsigned() ^ (1 << 127));
        Ok(())
    }

    fn list(&mut self, lex: &str) -> EvalResult<()> {
        let Some(items) = Items::new(lex) else {
            // text that is no list comes last
            self.tag(":")?;
            return self.text(lex);
        };
        let held = charged(self.walk.ctx, 0)?;
        for item in items {
            self.walk.step()?;
            let item = item.unwrap_or("null");
            self.walk.admit(&held, item.len())?;
            match item_value(item) {
                None => self.tag("9")?,
                Some(v) => {
                    self.room(1)?;
                    let _ = write!(self.out, "{}", rank(&v));
                    self.value(&v)?;
                }
            }
        }
        self.tag("0")
    }

    /// A value in SPARQL's order: its kind, the kind of a literal, and the value.
    fn value(&mut self, v: &Value) -> EvalResult<()> {
        if let Some(lex) = list_lex(v) {
            self.tag("28")?;
            return self.list(lex);
        }
        if v.is_numeric() {
            self.tag("22")?;
            return self.number(v);
        }
        if let Some(d) = as_duration(v) {
            self.tag("27")?;
            let (days, rest) = duration_order_key(d);
            self.fixed(days)?;
            return self.fixed(rest);
        }
        match v {
            Value::BNode(s) => {
                self.tag("0")?;
                self.text(s)
            }
            Value::Iri(s) => {
                self.tag("1")?;
                self.text(s)
            }
            Value::Triple(t) => {
                self.tag("3")?;
                self.value(&Value::from_term(&t.subject.clone().into()))?;
                self.value(&Value::from_term(&t.predicate.clone().into()))?;
                self.value(&Value::from_term(&t.object))
            }
            Value::Str(s) => {
                self.tag("20")?;
                self.text(s)
            }
            Value::Lang(s, lang) => {
                self.tag("21")?;
                self.text(s)?;
                self.text(&lang.to_ascii_lowercase())
            }
            Value::Bool(b) => self.tag(if *b { "231" } else { "230" }),
            Value::DateTime(x) => {
                self.tag("24")?;
                self.fixed(temporal_instant(x.to_be_bytes()))
            }
            Value::Date(x) => {
                self.tag("25")?;
                self.fixed(temporal_instant(x.to_be_bytes()))
            }
            Value::Time(x) => {
                self.tag("26")?;
                self.fixed(temporal_instant(x.to_be_bytes()))
            }
            v => {
                self.tag("29")?;
                self.text(&v.lexical()?)?;
                self.text(v.datatype()?.as_str())
            }
        }
    }

    /// A number by its exact value: its sign, the exponent of `0.d₁d₂… × 10ⁿ` and the
    /// digits. A negative number has the complement of both. NaN comes last.
    fn number(&mut self, v: &Value) -> EvalResult<()> {
        let float = match Num::of(v)? {
            Num::Float(x) => Some(f64::from(f32::from(x))),
            Num::Double(x) => Some(f64::from(x)),
            _ => None,
        };
        let text: Arc<str> = match float {
            Some(x) if x.is_nan() => return self.tag("5"),
            Some(x) if x.is_infinite() => return self.tag(if x > 0.0 { "4" } else { "0" }),
            // no double has more than 767 significant digits
            Some(x) => format!("{x:.766e}").into(),
            None => v.lexical()?,
        };
        let (number, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let exponent: i64 = exponent.parse().map_err(|_| TypeError)?;
        let (negative, number) = match number.strip_prefix('-') {
            Some(n) => (true, n),
            None => (false, number.trim_start_matches('+')),
        };
        let (whole, part) = number.split_once('.').unwrap_or((number, ""));
        let digits = || whole.bytes().chain(part.bytes());
        let len = whole.len() + part.len();
        let lead = digits().take_while(|d| *d == b'0').count();
        if lead == len {
            return self.tag("2");
        }
        let trail = digits().rev().take_while(|d| *d == b'0').count();
        let exponent = exponent + whole.len() as i64 - lead as i64;
        let ordered = exponent.cast_unsigned() ^ (1 << 63);
        self.room(len.saturating_add(18))?;
        let (sign, ordered, end) = if negative {
            ('1', !ordered, '~')
        } else {
            ('3', ordered, ' ')
        };
        let _ = write!(self.out, "{sign}{ordered:016x}");
        for d in digits().skip(lead).take(len - lead - trail) {
            let d = if negative { b'0' + (b'9' - d) } else { d };
            self.out.push(char::from(d));
        }
        self.out.push(end);
        Ok(())
    }
}

/// The list literal of `items` (`None` for null).
pub fn list_literal<'a>(items: impl IntoIterator<Item = Option<&'a Term>>) -> oxrdf::Literal {
    let mut lex = String::from("[");
    for (i, t) in items.into_iter().enumerate() {
        if i > 0 {
            lex.push(' ');
        }
        match t {
            Some(t) => {
                let _ = write!(lex, "{t}");
            }
            None => lex.push_str("null"),
        }
    }
    lex.push(']');
    oxrdf::Literal::new_typed_literal(lex, oxrdf::NamedNode::new_unchecked(LIST))
}

/// The text of a string, with or without a language tag.
fn text_of(v: &Value) -> Option<&str> {
    v.string_arg().ok().map(|(s, _)| s)
}

fn list_lex(v: &Value) -> Option<&Arc<str>> {
    match v {
        Value::Other { lex, dt } if &**dt == LIST => Some(lex),
        _ => None,
    }
}

// ----------------------------------------------------------------- functions ------

fn charged<'c>(ctx: &'c Ctx, bytes: usize) -> EvalResult<Charge<'c>> {
    ctx.charge(bytes as u64).map_err(|e| {
        ctx.fail_memory(&e);
        TypeError
    })
}

fn value<'c>(v: Value) -> EvalResult<ChargedVal<'c>> {
    Ok(ChargedVal::uncharged(Val::V(v)))
}

fn boolean<'c>(b: bool) -> EvalResult<ChargedVal<'c>> {
    value(Value::Bool(b))
}

fn integer<'c>(n: i64) -> EvalResult<ChargedVal<'c>> {
    value(Value::Integer(n.into()))
}

fn double<'c>(x: f64) -> EvalResult<ChargedVal<'c>> {
    value(Value::Double(x.into()))
}

/// A string of at most `bound` bytes that `build` writes, admitted before it grows.
fn string<'c>(
    ctx: &'c Ctx,
    bound: usize,
    build: impl FnOnce(&mut String),
) -> EvalResult<ChargedVal<'c>> {
    let scratch = charged(ctx, bound.saturating_add(16))?;
    let mut out = String::with_capacity(bound);
    build(&mut out);
    finish_charged_string(ctx, None, out, scratch)
}

fn is_integer(v: &Value) -> bool {
    matches!(v, Value::Integer(_) | Value::BigInteger(_))
}

fn small_integer(v: &Value) -> EvalResult<i64> {
    match v {
        Value::Integer(n) => Ok(i64::from(*n)),
        _ => Err(TypeError),
    }
}

/// Cypher equality of two values that are not null: SPARQL's `=`, and false where the
/// types cannot be compared. `None` is null, which only lists that hold a null give. An
/// error means that the request is stopped or has no memory for the elements of a list.
fn cypher_equals(ctx: &Ctx, a: &Value, b: &Value) -> EvalResult<Option<bool>> {
    equal(&mut Walk::new(ctx), a, b)
}

fn equal(walk: &mut Walk<'_>, a: &Value, b: &Value) -> EvalResult<Option<bool>> {
    match (a, b) {
        (Value::Other { lex: x, dt: d }, Value::Other { lex: y, dt: e }) => {
            if d == e && &**d == LIST {
                equal_lists(walk, x, y)
            } else {
                Ok(Some(d == e && x == y))
            }
        }
        _ => Ok(Some(equals(a, b).unwrap_or(false))),
    }
}

/// The position of a value's type in Cypher's `ORDER BY`. Null has no rank here.
fn rank(v: &Value) -> i64 {
    match v {
        Value::Iri(_) | Value::BNode(_) => 1,
        Value::Triple(_) => 2,
        v if list_lex(v).is_some() => 3,
        Value::DateTime(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Duration(_)
        | Value::YearMonth(_)
        | Value::DayTime(_) => 5,
        Value::Bool(_) => 7,
        v if v.is_numeric() => 8,
        _ => 6,
    }
}

/// The `nth` key under which a number joins with the numbers equal to it, if it has one.
///
/// SPARQL compares two integers or decimals exactly, a number with an `xsd:float` as
/// floats, and any other pair as doubles. That relation is not transitive, so no single
/// key serves both sides of a join. One side therefore takes key 0 alone, and the stored
/// side takes all its keys, of which at most one matches. A pair that shares a key can
/// still differ, so `=` is tested after the join.
///
/// Fine keys are doubles and tell large integers apart. They are complete while the
/// stored side has no `xsd:float`: key 1 of a stored integer or decimal is the double of
/// its float, for a float on the other side.
///
/// Coarse keys are floats, for a stored side that has `xsd:float` values. Rounding by way
/// of a double can miss the direct float of an integer or decimal by one step, so a
/// stored float also takes both of its neighbours, and a stored integer or decimal its
/// direct float.
fn join_key(n: Num<'_>, coarse: bool, nth: i64) -> Option<f64> {
    let wide = f64::from(n.to_double());
    let direct = f32::from(n.to_float());
    let exact = !matches!(n, Num::Float(_) | Num::Double(_));
    let base = if coarse { f64::from(wide as f32) } else { wide };
    let key = match (nth, n) {
        (0, _) => base,
        (1, _) if exact && f64::from(direct) != base => f64::from(direct),
        (1, Num::Float(_)) if coarse => f64::from(direct.next_up()),
        (2, Num::Float(_)) if coarse => f64::from(direct.next_down()),
        _ => return None,
    };
    // NaN equals nothing, and the zeros are equal
    (!key.is_nan()).then_some(key + 0.0)
}

/// A float as Cypher writes it: `1.0`, `0.001`, `1.0E21`.
fn write_float(out: &mut String, x: f64) {
    let _ = if x.is_nan() {
        write!(out, "NaN")
    } else if x.is_infinite() {
        write!(out, "{}", if x > 0.0 { "Infinity" } else { "-Infinity" })
    } else if x != 0.0 && !(1e-3..1e7).contains(&x.abs()) {
        let text = format!("{x:e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let point = if mantissa.contains('.') { "" } else { ".0" };
        write!(out, "{mantissa}{point}E{exponent}")
    } else {
        write!(out, "{x:?}")
    };
}

/// The text of a value under `toString()`; an error for nodes, relationships and lists.
fn write_text(out: &mut String, v: &Value) -> EvalResult<()> {
    if list_lex(v).is_some() || !v.is_literal() {
        return Err(TypeError);
    }
    match v {
        Value::Double(d) => write_float(out, f64::from(*d)),
        Value::Float(f) => write_float(out, f64::from(f32::from(*f))),
        _ => match text_of(v) {
            Some(s) => out.push_str(s),
            None => out.push_str(&v.lexical()?),
        },
    }
    Ok(())
}

/// An upper bound of the bytes [`write_text`] writes, without decoding a big number.
fn text_bound(v: &Value) -> usize {
    text_of(v).map_or_else(
        || match v {
            Value::Other { lex, .. } => lex.len(),
            Value::BigInteger(_) | Value::BigDecimal(_) => {
                v.lexical().map_or(64, |l| l.len().max(64))
            }
            _ => 64,
        },
        |s| s.len().max(64),
    )
}

/// Call the Cypher function `local` with `n` arguments.
pub(super) fn call<'c>(
    local: &str,
    n: usize,
    arg: impl Fn(usize) -> EvalResult<Arg<'c>>,
    ctx: &'c Ctx,
) -> EvalResult<ChargedVal<'c>> {
    match local {
        "cypherAdd" => {
            let (a, _a) = arg(0)?;
            let (b, _b) = arg(1)?;
            if list_lex(&a).is_some() || list_lex(&b).is_some() {
                return append(ctx, &a, &b);
            }
            if a.is_string() || b.is_string() {
                let mut failed = false;
                let out = string(ctx, text_bound(&a) + text_bound(&b), |out| {
                    failed = write_text(out, &a).is_err() || write_text(out, &b).is_err();
                })?;
                return if failed { Err(TypeError) } else { Ok(out) };
            }
            Ok(ChargedVal::uncharged(super::expr::add_values(&a, &b)?))
        }
        "cypherDiv" => {
            let (a, _a) = arg(0)?;
            let (b, _b) = arg(1)?;
            if is_integer(&a) && is_integer(&b) {
                return value(super::fnlib::numeric_integer_divide(
                    Num::of(&a)?,
                    Num::of(&b)?,
                )?);
            }
            value(arith(NumOp::Div, &a, &b)?)
        }
        "cypherEq" => {
            let (a, _a) = arg(0)?;
            let (b, _b) = arg(1)?;
            boolean(cypher_equals(ctx, &a, &b)?.ok_or(TypeError)?)
        }
        // `x IN [a, b, …]`: true when one is equal, null when none is and one is null
        "cypherIn" => {
            let (x, _x) = arg(0)?;
            let mut null = false;
            // one walk for all candidates, so that many short lists reach its checks
            let mut walk = Walk::new(ctx);
            for i in 1..n {
                walk.step()?;
                match arg(i) {
                    Ok((v, _v)) => match equal(&mut walk, &x, &v)? {
                        Some(true) => return boolean(true),
                        Some(false) => {}
                        None => null = true,
                    },
                    Err(_) => null = true,
                }
            }
            if null { Err(TypeError) } else { boolean(false) }
        }
        // true for every value; an error for null, which the caller turns into false
        "cypherBound" => {
            arg(0)?;
            boolean(true)
        }
        // a boolean operand: another type is a type error in Cypher, and null here
        "cypherBool" => match arg(0)?.0 {
            Value::Bool(b) => boolean(b),
            _ => Err(TypeError),
        },
        "cypherRank" => integer(rank(&arg(0)?.0)),
        // what a value sorts by among the values of its rank, see `OrderKey`
        "cypherOrder" => {
            let (v, c) = arg(0)?;
            if let Some(lex) = list_lex(&v) {
                let key = order_key(ctx, lex)?;
                return finish_charged_string(ctx, None, key.out, key.held);
            }
            Ok(ChargedVal {
                val: Val::V(v),
                charge: c,
            })
        }
        // a key for joins on equality, see `join_key`
        "cypherKey" => {
            let (v, c) = arg(0)?;
            let coarse = n > 1 && matches!(arg(1)?.0, Value::Bool(true));
            let nth = if n > 2 { small_integer(&arg(2)?.0)? } else { 0 };
            if v.is_numeric() {
                return double(join_key(Num::of(&v)?, coarse, nth).ok_or(TypeError)?);
            }
            if nth != 0 {
                return Err(TypeError);
            }
            match &v {
                // values of these types are equal in more ways than one term shows
                Value::Other { dt, .. } if super::cdt::is_cdt(dt) => integer(6),
                v if rank(v) == 5 => integer(5),
                _ => Ok(ChargedVal {
                    val: Val::V(v),
                    charge: c,
                }),
            }
        }
        "cypherSize" => {
            let (v, _v) = arg(0)?;
            match list_lex(&v) {
                Some(lex) => {
                    let _items = charged(ctx, lex.len().saturating_mul(4))?;
                    integer(list_items(lex).ok_or(TypeError)?.len() as i64)
                }
                None => integer(text_of(&v).ok_or(TypeError)?.chars().count() as i64),
            }
        }
        // the text of a string without its language tag
        "cypherStr" => {
            let (v, _v) = arg(0)?;
            if let Value::Str(_) = v {
                return Ok(ChargedVal {
                    val: Val::V(v),
                    charge: _v,
                });
            }
            let s = text_of(&v).ok_or(TypeError)?;
            string(ctx, s.len(), |out| out.push_str(s))
        }
        "cypherToString" => {
            let (v, _v) = arg(0)?;
            let mut failed = false;
            let out = string(ctx, text_bound(&v), |out| {
                failed = write_text(out, &v).is_err()
            })?;
            if failed { Err(TypeError) } else { Ok(out) }
        }
        "cypherToInteger" => {
            let (v, _v) = arg(0)?;
            if is_integer(&v) {
                return value(v);
            }
            let x = match text_of(&v) {
                Some(s) => {
                    let s = s.trim();
                    if let Ok(n) = s.parse::<i64>() {
                        return integer(n);
                    }
                    parse_float(s)?
                }
                None => f64::from(Num::of(&v)?.to_double()),
            };
            // the range in which every truncated double is an `i64`
            if x.is_finite() && x.abs() < 9.2e18 {
                integer(x.trunc() as i64)
            } else {
                Err(TypeError)
            }
        }
        "cypherToFloat" => {
            let (v, _v) = arg(0)?;
            double(match text_of(&v) {
                Some(s) => parse_float(s.trim())?,
                None => f64::from(Num::of(&v)?.to_double()),
            })
        }
        "cypherToBoolean" => {
            let (v, _v) = arg(0)?;
            match &v {
                Value::Bool(b) => boolean(*b),
                v => {
                    let s = text_of(v).ok_or(TypeError)?.trim();
                    if s.eq_ignore_ascii_case("true") {
                        boolean(true)
                    } else if s.eq_ignore_ascii_case("false") {
                        boolean(false)
                    } else {
                        Err(TypeError)
                    }
                }
            }
        }
        // `substring(s, start[, length])`, zero-based
        "cypherSubstring" => {
            let (v, _v) = arg(0)?;
            let s = text_of(&v).ok_or(TypeError)?;
            let start = usize::try_from(small_integer(&arg(1)?.0)?).map_err(|_| TypeError)?;
            let len = if n > 2 {
                usize::try_from(small_integer(&arg(2)?.0)?).map_err(|_| TypeError)?
            } else {
                usize::MAX
            };
            string(ctx, s.len(), |out| {
                out.extend(s.chars().skip(start).take(len))
            })
        }
        "cypherRight" => {
            let (v, _v) = arg(0)?;
            let s = text_of(&v).ok_or(TypeError)?;
            let len = usize::try_from(small_integer(&arg(1)?.0)?).map_err(|_| TypeError)?;
            let skip = s.chars().count().saturating_sub(len);
            string(ctx, s.len(), |out| out.extend(s.chars().skip(skip)))
        }
        // `replace(s, search, replacement)` of plain text, not of a regular expression
        "cypherReplace" => {
            let (v, _v) = arg(0)?;
            let (f, _f) = arg(1)?;
            let (t, _t) = arg(2)?;
            let s = text_of(&v).ok_or(TypeError)?;
            let from = text_of(&f).ok_or(TypeError)?;
            let to = text_of(&t).ok_or(TypeError)?;
            if from.is_empty() {
                return string(ctx, s.len(), |out| out.push_str(s));
            }
            let bound = s
                .len()
                .saturating_add(s.matches(from).count().saturating_mul(to.len()));
            string(ctx, bound, |out| {
                for (i, part) in s.split(from).enumerate() {
                    if i > 0 {
                        out.push_str(to);
                    }
                    out.push_str(part);
                }
            })
        }
        "cypherReverse" => {
            let (v, _v) = arg(0)?;
            let s = text_of(&v).ok_or(TypeError)?;
            string(ctx, s.len(), |out| out.extend(s.chars().rev()))
        }
        "cypherSign" => {
            let (v, _v) = arg(0)?;
            let x = f64::from(Num::of(&v)?.to_double());
            if x.is_nan() {
                return Err(TypeError);
            }
            integer(i64::from(x > 0.0) - i64::from(x < 0.0))
        }
        "cypherElementId" => {
            let (v, _v) = arg(0)?;
            match &v {
                Value::Iri(i) => string(ctx, i.len(), |out| out.push_str(i)),
                Value::BNode(b) => string(ctx, b.len() + 2, |out| {
                    let _ = write!(out, "_:{b}");
                }),
                Value::Triple(_) => {
                    // the identity nests at most two triple terms of the view
                    let _decode = charged(ctx, 256)?;
                    let text = v.to_term().to_string();
                    let scratch = charged(ctx, text.capacity())?;
                    finish_charged_string(ctx, None, text, scratch)
                }
                _ => Err(TypeError),
            }
        }
        // the list of the arguments, null included
        "cypherList" => sequence(ctx, n, arg, false),
        // the alternating nodes and relationships of a path, whose list arguments are
        // parts of it; null when a part is null
        "cypherPath" => sequence(ctx, n, arg, true),
        "cypherNodes" => every_other(ctx, &arg(0)?.0, 0),
        "cypherRels" => every_other(ctx, &arg(0)?.0, 1),
        "cypherLength" => {
            let (v, _v) = arg(0)?;
            let lex = list_lex(&v).ok_or(TypeError)?;
            let _items = charged(ctx, lex.len().saturating_mul(4))?;
            integer((list_items(lex).ok_or(TypeError)?.len() / 2) as i64)
        }
        _ => Err(TypeError),
    }
}

/// A list value of text whose bytes `charge` already holds.
fn list_value<'c>(lex: String, charge: Charge<'c>) -> ChargedVal<'c> {
    let lex: Arc<str> = lex.into();
    // the buffer is gone, so this only gives bytes back
    let _ = charge.resize(lex.len() as u64 + 32);
    ChargedVal {
        val: Val::V(Value::Other {
            lex,
            dt: LIST.into(),
        }),
        charge: Some(charge),
    }
}

fn sequence<'c>(
    ctx: &'c Ctx,
    n: usize,
    arg: impl Fn(usize) -> EvalResult<Arg<'c>>,
    path: bool,
) -> EvalResult<ChargedVal<'c>> {
    let held = charged(ctx, 64)?;
    let grow = |bytes: usize| {
        held.add(bytes as u64).map_err(|e| {
            ctx.fail_memory(&e);
            TypeError
        })
    };
    let mut lex = String::from("[");
    for i in 0..n {
        let (v, _v) = match arg(i) {
            Ok(v) => v,
            Err(e) if path => return Err(e),
            Err(_) => {
                grow(16)?;
                if lex.len() > 1 {
                    lex.push(' ');
                }
                lex.push_str("null");
                continue;
            }
        };
        let decoded;
        let piece: &str = match list_lex(&v) {
            Some(l) if path => l
                .strip_prefix('[')
                .and_then(|l| l.strip_suffix(']'))
                .ok_or(TypeError)?,
            _ => {
                // escapes at most double the text, and the term and the text both live
                let bytes = match &v {
                    Value::Iri(i) => i.len(),
                    Value::Triple(_) => 512,
                    v => text_bound(v),
                };
                grow(bytes.saturating_mul(4).saturating_add(64))?;
                decoded = v.to_term().to_string();
                &decoded
            }
        };
        if piece.is_empty() {
            continue;
        }
        // the text doubles as it grows, and the last copy moves it into its value
        grow(piece.len().saturating_mul(3).saturating_add(3))?;
        if lex.len() > 1 {
            lex.push(' ');
        }
        lex.push_str(piece);
    }
    lex.push(']');
    Ok(list_value(lex, held))
}

/// The elements of a path at the even places (its nodes) or the odd ones.
fn every_other<'c>(ctx: &'c Ctx, v: &Value, first: usize) -> EvalResult<ChargedVal<'c>> {
    let lex = list_lex(v).ok_or(TypeError)?;
    let held = charged(ctx, lex.len().saturating_mul(6).saturating_add(64))?;
    let items = list_items(lex).ok_or(TypeError)?;
    let mut out = String::from("[");
    for item in items.into_iter().skip(first).step_by(2) {
        if out.len() > 1 {
            out.push(' ');
        }
        out.push_str(item);
    }
    out.push(']');
    Ok(list_value(out, held))
}

fn parse_float(s: &str) -> EvalResult<f64> {
    // Rust also reads `inf` and `nan`, which Cypher does not
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'))
    {
        return Err(TypeError);
    }
    s.parse().map_err(|_| TypeError)
}

/// `list + list`, `list + element` and `element + list`.
fn append<'c>(ctx: &'c Ctx, a: &Value, b: &Value) -> EvalResult<ChargedVal<'c>> {
    let part = |v: &Value| -> EvalResult<String> {
        Ok(match list_lex(v) {
            Some(lex) => lex
                .strip_prefix('[')
                .and_then(|l| l.strip_suffix(']'))
                .ok_or(TypeError)?
                .to_string(),
            None => v.to_term().to_string(),
        })
    };
    let bound = |v: &Value| match list_lex(v) {
        Some(lex) => lex.len(),
        None => text_bound(v).saturating_mul(2).saturating_add(64),
    };
    let size = bound(a).saturating_add(bound(b)).saturating_add(3);
    let scratch = charged(ctx, size.saturating_mul(3))?;
    let (x, y) = (part(a)?, part(b)?);
    let gap = if x.is_empty() || y.is_empty() {
        ""
    } else {
        " "
    };
    let lex: Arc<str> = format!("[{x}{gap}{y}]").into();
    drop((x, y));
    let _ = scratch.resize(lex.len() as u64 + 32);
    Ok(ChargedVal {
        val: Val::V(Value::Other {
            lex,
            dt: LIST.into(),
        }),
        charge: Some(scratch),
    })
}

// ---------------------------------------------------------------- aggregates ------

/// The value of a Cypher aggregate over one group's values in input order, after
/// DISTINCT, or `None` when `iri` names another aggregate. An unbound value and an
/// expression error are both null, which every Cypher aggregate skips.
pub(super) fn aggregate(
    ctx: &Ctx,
    iri: &str,
    vals: &[std::result::Result<Id, ()>],
) -> Option<Result<Id>> {
    let present = || {
        vals.iter()
            .filter_map(|v| v.ok())
            .filter(|id| *id != Id::UNDEF)
    };
    Some(match iri {
        COLLECT => collect(ctx, present()),
        STDEV => deviation(ctx, present(), false),
        STDEVP => deviation(ctx, present(), true),
        MIN => extreme(ctx, present(), Ordering::Less),
        MAX => extreme(ctx, present(), Ordering::Greater),
        _ => return None,
    })
}

/// A list of the values. The text is admitted before each growth, and each decoded term
/// is charged until it is written.
fn collect(ctx: &Ctx, ids: impl Iterator<Item = Id>) -> Result<Id> {
    let text = ctx.charge(64)?;
    let mut lex = String::from("[");
    for (i, id) in ids.enumerate() {
        if i.is_multiple_of(1024) {
            ctx.check()?;
        }
        let decode = ctx.charge(0)?;
        let Some(term) = ctx.term_checked_into(id, &decode)? else {
            continue;
        };
        // escapes at most double the text, and a triple term adds its delimiters
        let need = decode.bytes().saturating_mul(2).saturating_add(64);
        let item = ctx.charge(need)?;
        let piece = term.to_string();
        let end = lex.len() + piece.len() + 2;
        if end > lex.capacity() {
            let target = end.max(lex.capacity().saturating_mul(2));
            // both buffers live while the text moves
            text.add(target as u64)?;
            let old = lex.capacity() as u64;
            lex.reserve_exact(target - lex.len());
            text.resize(64 + lex.capacity() as u64)?;
            debug_assert!(lex.capacity() as u64 >= old);
        }
        if lex.len() > 1 {
            lex.push(' ');
        }
        lex.push_str(&piece);
        drop(item);
    }
    lex.push(']');
    let _copy = ctx.charge(lex.len() as u64 + 32)?;
    ctx.try_intern_value(&Value::Other {
        lex: lex.into(),
        dt: LIST.into(),
    })
}

fn deviation(ctx: &Ctx, ids: impl Iterator<Item = Id>, population: bool) -> Result<Id> {
    let mut acc = StatAcc::default();
    let mut rows = 0u64;
    for id in ids {
        if rows.is_multiple_of(1024) {
            ctx.check()?;
        }
        rows += 1;
        acc.add(ctx, Some(id))?;
    }
    // Cypher gives 0.0 where the deviation is undefined
    if rows == 0 || !population && rows == 1 {
        return ctx.try_intern_value(&Value::Double(Double::from(0.0)));
    }
    acc.try_finish(
        ctx,
        Arq::Stat {
            population,
            root: true,
        },
    )
}

/// The first value that is `want` every other one, by the rank of its type and then by
/// SPARQL's order, or by its key for a list.
fn extreme(ctx: &Ctx, ids: impl Iterator<Item = Id>, want: Ordering) -> Result<Id> {
    struct Best<'c> {
        id: Id,
        rank: i64,
        value: Value,
        key: Option<OrderKey<'c>>,
        _credit: Charge<'c>,
    }
    let mut best: Option<Best<'_>> = None;
    for (i, id) in ids.enumerate() {
        if i.is_multiple_of(1024) {
            ctx.check()?;
        }
        let credit = ctx.charge(0)?;
        let Some(value) = ctx.value_checked_into(id, &credit)? else {
            continue;
        };
        let key = match list_lex(&value).map(|lex| order_key(ctx, lex)) {
            Some(Ok(key)) => Some(key),
            Some(Err(TypeError)) => {
                // the request is stopped or out of memory
                ctx.check()?;
                continue;
            }
            None => None,
        };
        let rank = rank(&value);
        let better = best.as_ref().is_none_or(|b| {
            rank.cmp(&b.rank).then_with(|| match (&key, &b.key) {
                (Some(x), Some(y)) => x.out.cmp(&y.out),
                _ => order_cmp(Some(&value), Some(&b.value)),
            }) == want
        });
        if better {
            best = Some(Best {
                id,
                rank,
                value,
                key,
                _credit: credit,
            });
        }
    }
    Ok(best.map_or(Id::UNDEF, |b| b.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::{QueryOptions, query};
    use crate::store::Store;

    fn cell(expr: &str) -> Option<String> {
        let store = Store::in_memory(Default::default());
        let q = format!(
            "PREFIX spk: <urn:x-sparkles:> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> SELECT ({expr} AS ?x) {{}}"
        );
        let r = query(store.snapshot(), &q, &QueryOptions::default()).unwrap();
        let rows = r.rows().unwrap();
        rows.iter()
            .next()
            .and_then(|r| r.values().first().cloned().flatten())
            .map(|t| t.to_string())
    }

    const INT: &str = "^^<http://www.w3.org/2001/XMLSchema#integer>";
    const BOOL: &str = "^^<http://www.w3.org/2001/XMLSchema#boolean>";

    #[test]
    fn addition_and_division_follow_the_operand_types() {
        assert_eq!(cell("spk:cypherAdd(1, 2)"), Some(format!("\"3\"{INT}")));
        assert_eq!(cell("spk:cypherAdd('a', 1)"), Some("\"a1\"".into()));
        assert_eq!(
            cell("spk:cypherAdd('a'@en, 1.5e0)"),
            Some("\"a1.5\"".into())
        );
        assert_eq!(cell("spk:cypherAdd('a', <urn:x>)"), None);
        assert_eq!(cell("spk:cypherDiv(7, 2)"), Some(format!("\"3\"{INT}")));
        assert_eq!(cell("spk:cypherDiv(-7, 2)"), Some(format!("\"-3\"{INT}")));
        assert_eq!(cell("spk:cypherDiv(7, 0)"), None);
        assert!(cell("spk:cypherDiv(7, 2.0e0)").unwrap().contains("3.5"));
    }

    #[test]
    fn equality_is_false_across_types_and_null_with_null() {
        let t = |b: bool| Some(format!("\"{b}\"{BOOL}"));
        assert_eq!(cell("spk:cypherEq(1, 'a')"), t(false));
        assert_eq!(cell("spk:cypherEq(1, 1.0)"), t(true));
        assert_eq!(cell("spk:cypherEq('a', 'a'@en)"), t(false));
        assert_eq!(cell("spk:cypherEq(1, ?unbound)"), None);
        assert_eq!(cell("spk:cypherIn(1, 'a', 1.0)"), t(true));
        assert_eq!(cell("spk:cypherIn(1, 'a', ?unbound)"), None);
        assert_eq!(cell("spk:cypherIn(1, 'a')"), t(false));
    }

    /// The keys of the stored side and key 0 of the other side meet for every pair that
    /// `=` calls equal, and in at most one key.
    #[test]
    fn numeric_join_keys_cover_equality() {
        let typed = |lex: &str, t: &str| {
            let dt =
                oxrdf::NamedNode::new_unchecked(format!("http://www.w3.org/2001/XMLSchema#{t}"));
            Value::from_term(&oxrdf::Literal::new_typed_literal(lex, dt).into())
        };
        let mut values = Vec::new();
        for n in [
            "0",
            "-0",
            "1",
            "34",
            "16777216",
            "16777217",
            "16777219",
            "-16777217",
            "9007199254740993",
            // halfway between two floats once it has been rounded to a double
            "1152921573326323713",
            "1152921573326323712",
            "340282366920938463463374607431768211456",
        ] {
            for t in ["integer", "decimal", "float", "double"] {
                values.push(typed(n, t));
            }
        }
        for n in ["0.1", "0.5", "16777216.5", "0.100000001490116119"] {
            for t in ["decimal", "float", "double"] {
                values.push(typed(n, t));
            }
        }
        for t in ["float", "double"] {
            for n in ["INF", "-INF", "NaN", "3.4028235E38"] {
                values.push(typed(n, t));
            }
        }
        for stored in &values {
            for coarse in [false, true] {
                if !coarse && matches!(stored, Value::Float(_)) {
                    continue;
                }
                let n = Num::of(stored).unwrap();
                let mut keys: Vec<u64> = (0..3)
                    .filter_map(|i| join_key(n, coarse, i))
                    .map(f64::to_bits)
                    .collect();
                keys.sort_unstable();
                keys.dedup();
                for other in &values {
                    let key = join_key(Num::of(other).unwrap(), coarse, 0).map(f64::to_bits);
                    let hits = keys.iter().filter(|k| Some(**k) == key).count();
                    assert!(hits <= 1);
                    if equals(other, stored).unwrap() {
                        assert_eq!(
                            hits,
                            1,
                            "{} = {} with coarse {coarse}",
                            other.to_term(),
                            stored.to_term()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn join_keys_are_null_where_a_value_has_no_further_key() {
        assert!(cell("spk:cypherKey(5)").unwrap().starts_with("\"5"));
        assert_eq!(cell("spk:cypherKey(5, false, 1)"), None);
        assert!(cell("spk:cypherKey(16777217, false, 1)").is_some());
        assert_eq!(cell("spk:cypherKey('a', true, 1)"), None);
        assert_eq!(cell("spk:cypherKey('a', true, 0)"), Some("\"a\"".into()));
        assert_eq!(cell("spk:cypherKey('NaN'^^xsd:double)"), None);
    }

    #[test]
    fn conversions_return_null_for_what_they_cannot_convert() {
        assert_eq!(cell("spk:cypherToString(1.0e0)"), Some("\"1.0\"".into()));
        assert_eq!(
            cell("spk:cypherToString(1.0e21)"),
            Some("\"1.0E21\"".into())
        );
        assert_eq!(
            cell("spk:cypherToInteger('42.9')"),
            Some(format!("\"42\"{INT}"))
        );
        assert_eq!(cell("spk:cypherToInteger('nan')"), None);
        assert_eq!(cell("spk:cypherToInteger(true)"), None);
        assert_eq!(
            cell("spk:cypherToBoolean('TRUE')"),
            Some(format!("\"true\"{BOOL}"))
        );
        assert_eq!(cell("spk:cypherToBoolean(1)"), None);
        assert_eq!(
            cell("spk:cypherSubstring('hello', 1, 3)"),
            Some("\"ell\"".into())
        );
        assert_eq!(cell("spk:cypherRight('hello', 3)"), Some("\"llo\"".into()));
        assert_eq!(
            cell("spk:cypherReplace('a.b.c', '.', '')"),
            Some("\"abc\"".into())
        );
    }

    #[test]
    fn a_path_is_flat_and_splits_into_nodes_and_relationships() {
        let path = "spk:cypherPath(<urn:a>, spk:cypherList(1, <urn:b>, 2), <urn:c>)";
        let list = |l: &str| Some(format!("\"{l}\"^^<{LIST}>"));
        assert_eq!(
            cell(&format!("spk:cypherNodes({path})")),
            list("[<urn:a> <urn:b> <urn:c>]")
        );
        assert_eq!(
            cell(&format!("spk:cypherLength({path})")),
            Some(format!("\"2\"{INT}"))
        );
        assert_eq!(cell("spk:cypherList(<urn:a>, 1/0)"), list("[<urn:a> null]"));
        assert_eq!(cell("spk:cypherPath(<urn:a>, 1/0)"), None);
    }

    #[test]
    fn a_collected_list_keeps_order_and_skips_null() {
        let store = Store::in_memory(Default::default());
        let pattern = spargebra::SparqlParser::new()
            .parse_query(
                "SELECT ?v { { SELECT ?v { VALUES ?v { 3 \"b c\\\"\" UNDEF 1 <urn:x> } } ORDER BY DESC(?v) } }",
            )
            .unwrap();
        let spargebra::Query::Select { pattern, .. } = pattern else {
            unreachable!()
        };
        let v = spargebra::term::Variable::new_unchecked("v");
        let out = spargebra::term::Variable::new_unchecked("out");
        let q = spargebra::Query::Select {
            dataset: None,
            base_iri: None,
            pattern: spargebra::algebra::GraphPattern::Group {
                inner: Box::new(pattern),
                variables: vec![],
                aggregates: vec![(
                    out,
                    spargebra::algebra::AggregateExpression::FunctionCall {
                        name: spargebra::algebra::AggregateFunction::Custom(
                            oxrdf::NamedNode::new_unchecked(COLLECT),
                        ),
                        expr: spargebra::algebra::Expression::Variable(v),
                        distinct: false,
                    },
                )],
            },
        };
        let r = crate::sparql::execute_query(store.snapshot(), &q, &QueryOptions::default(), 0.0)
            .unwrap();
        let rows = r.rows().unwrap();
        let row = rows.iter().next().unwrap();
        let Some(Some(Term::Literal(l))) = row.values().first().cloned() else {
            panic!("no list");
        };
        assert_eq!(l.datatype().as_str(), LIST);
        let items = list_items(l.value()).unwrap();
        assert_eq!(items.len(), 4);
        let at = |s: &str| items.iter().position(|i| i.contains(s)).unwrap();
        assert!(at("\"3\"") < at("\"1\""));
        assert_eq!(items[at("b c")], "\"b c\\\"\"");
    }

    #[test]
    fn list_items_split_outside_quotes_iris_and_triple_terms() {
        assert_eq!(list_items("[]").unwrap(), Vec::<&str>::new());
        let l = "[\"a b\"@en <<( <urn:s> <urn:p> \"x )>> y\" )>> null _:b1]";
        assert_eq!(
            list_items(l).unwrap(),
            [
                "\"a b\"@en",
                "<<( <urn:s> <urn:p> \"x )>> y\" )>>",
                "null",
                "_:b1"
            ]
        );
        assert_eq!(list_items("[  <urn:a>  1 ]").unwrap(), ["<urn:a>", "1"]);
        assert!(list_items("[<urn:open]").is_none());
        assert!(list_items("nope").is_none());
        assert!(list_items("[\"open]").is_none());
    }

    fn list(items: &str) -> Value {
        Value::Other {
            lex: format!("[{items}]").into(),
            dt: LIST.into(),
        }
    }

    /// An integer, a decimal and a double as elements of a list.
    fn number(lex: &str, t: &str) -> String {
        format!("\"{lex}\"^^<http://www.w3.org/2001/XMLSchema#{t}>")
    }

    #[test]
    fn lists_are_equal_by_their_elements() {
        let (one, exact) = (number("1", "integer"), number("1.0", "decimal"));
        let ctx = Ctx::new(Store::in_memory(Default::default()).snapshot());
        let eq = |a: &str, b: &str| cypher_equals(&ctx, &list(a), &list(b)).unwrap();
        assert_eq!(eq("", ""), Some(true));
        assert_eq!(eq(&one, &exact), Some(true));
        assert_eq!(eq(&one, "\"1\""), Some(false));
        assert_eq!(eq(&one, &format!("{one} {one}")), Some(false));
        assert_eq!(eq(&one, "null"), None);
        assert_eq!(eq("null", "null"), None);
        // a difference decides, whatever the nulls are
        assert_eq!(eq("null \"a\"", "null \"b\""), Some(false));
        assert_eq!(eq("null", "null null"), Some(false));
        assert_eq!(eq("<urn:a> _:b", "<urn:a> _:b"), Some(true));
        assert_eq!(
            cypher_equals(&ctx, &list(&one), &Value::Bool(true)),
            Ok(Some(false))
        );
        // a list inside a list
        let nest = |items: &str| list(items).to_term().to_string();
        assert_eq!(eq(&nest(&one), &nest(&exact)), Some(true));
        assert_eq!(eq(&nest(&one), &nest("null")), None);

        let t = |b: bool| Some(format!("\"{b}\"{BOOL}"));
        let (a, b) = ("spk:cypherList(1, 1/0)", "spk:cypherList(1, 2)");
        assert_eq!(cell(&format!("spk:cypherEq({a}, {b})")), None);
        assert_eq!(cell(&format!("spk:cypherIn({b}, {a})")), None);
        assert_eq!(cell(&format!("spk:cypherIn({b}, {a}, {b})")), t(true));
        assert_eq!(
            cell(&format!("spk:cypherIn({b}, spk:cypherList(3), 1)")),
            t(false)
        );
    }

    #[test]
    fn lists_compare_by_the_first_difference() {
        let (one, two) = (number("1", "integer"), number("2", "integer"));
        let ctx = Ctx::new(Store::in_memory(Default::default()).snapshot());
        let cmp = |a: &str, b: &str| compare_lists(&ctx, &list(a), &list(b)).ok().flatten();
        assert_eq!(cmp(&one, &two), Some(Ordering::Less));
        assert_eq!(cmp(&two, &one), Some(Ordering::Greater));
        assert_eq!(cmp(&one, &one), Some(Ordering::Equal));
        assert_eq!(cmp(&one, &format!("{one} null")), Some(Ordering::Less));
        assert_eq!(
            cmp(&format!("{one} null"), &format!("{two} null")),
            Some(Ordering::Less)
        );
        assert_eq!(cmp(&format!("{one} {two}"), &format!("{one} null")), None);
        assert_eq!(cmp(&one, "\"a\""), None);
        let nest = |items: &str| list(items).to_term().to_string();
        assert_eq!(cmp(&nest(&one), &nest(&two)), Some(Ordering::Less));
        assert_eq!(cmp(&nest(&one), &nest("null")), None);
        assert_eq!(
            compare_lists(&ctx, &list(&one), &Value::Bool(true)),
            Err(TypeError)
        );
        let t = |b: bool| Some(format!("\"{b}\"{BOOL}"));
        assert_eq!(cell("spk:cypherList(1, 2) < spk:cypherList(1, 3)"), t(true));
        assert_eq!(cell("spk:cypherList(1, 2) >= spk:cypherList(1, 1/0)"), None);
    }

    fn key_of(ctx: &Ctx, v: &Value) -> String {
        order_key(ctx, list_lex(v).unwrap()).unwrap().out
    }

    /// Cypher sorts strings before booleans before numbers before null inside a list.
    #[test]
    fn lists_sort_by_their_elements() {
        let ctx = Ctx::new(Store::in_memory(Default::default()).snapshot());
        let n = |lex: &str| number(lex, "integer");
        let nest = |items: &str| list(items).to_term().to_string();
        let sorted = [
            list(""),
            list("<urn:a>"),
            list("<urn:a> <urn:a>"),
            list("<urn:b>"),
            list(&nest("")),
            list(&nest(&n("1"))),
            list(&format!("{} {}", nest(&n("1")), n("0"))),
            list(&nest(&format!("{} {}", n("1"), n("0")))),
            list("\"a\""),
            list(&format!("\"a\" {}", n("1"))),
            list("\"a\" null"),
            list("\"ab\""),
            list("\"b\""),
            list(&number("false", "boolean")),
            list(&number("true", "boolean")),
            list(&n("2")),
            list(&format!("{} \"a\"", n("2"))),
            list(&n("10")),
            list("null"),
            list("null \"a\""),
        ];
        for (i, a) in sorted.iter().enumerate() {
            for (j, b) in sorted.iter().enumerate() {
                let order = key_of(&ctx, a).cmp(&key_of(&ctx, b));
                assert_eq!(order, i.cmp(&j), "{a:?} and {b:?}");
            }
        }
        assert_eq!(ctx.live_bytes(), 0);
    }

    /// Inside a list, values of one rank keep the order that `ORDER BY` gives them.
    #[test]
    fn the_key_of_a_list_has_the_order_of_its_values() {
        let ctx = Ctx::new(Store::in_memory(Default::default()).snapshot());
        let typed = |lex: &str, t: &str| {
            let dt =
                oxrdf::NamedNode::new_unchecked(format!("http://www.w3.org/2001/XMLSchema#{t}"));
            Value::from_term(&oxrdf::Literal::new_typed_literal(lex, dt).into())
        };
        let mut numbers = Vec::new();
        for lex in [
            "0",
            "-0",
            "1",
            "-1",
            "9",
            "10",
            "-10",
            "12",
            "123",
            "-12",
            "-123",
            "1200",
            "9007199254740993",
            "-9007199254740993",
            "9223372036854775807",
            "340282366920938463463374607431768211456",
            "-340282366920938463463374607431768211456",
        ] {
            for t in ["integer", "decimal", "float", "double"] {
                numbers.push(typed(lex, t));
            }
        }
        for lex in ["0.1", "-0.1", "0.001", "1.25", "-1.25", "0.12", "0.123"] {
            for t in ["decimal", "float", "double"] {
                numbers.push(typed(lex, t));
            }
        }
        for lex in ["INF", "-INF", "NaN", "1E30", "-1E30", "1E-30", "-1E-30"] {
            for t in ["float", "double"] {
                numbers.push(typed(lex, t));
            }
        }
        let strings = [
            "",
            "\0",
            "\0\0",
            "\0a",
            "\u{1}",
            "a",
            "a\0",
            "a\0b",
            "ab",
            "é",
            "\u{10FFFF}",
        ]
        .map(|s| Value::Str(s.into()))
        .to_vec();
        let times = [
            ("2020-01-01T00:00:00Z", "dateTime"),
            ("2020-01-01T00:00:00+02:00", "dateTime"),
            ("2019-12-31T23:00:00Z", "dateTime"),
            ("-0044-03-15T00:00:00Z", "dateTime"),
            ("2020-01-01", "date"),
            ("2019-01-01", "date"),
            ("10:00:00Z", "time"),
            ("10:00:00+01:00", "time"),
            ("P1M", "duration"),
            ("P30D", "dayTimeDuration"),
            ("P32D", "dayTimeDuration"),
            ("-P1Y", "yearMonthDuration"),
        ]
        .map(|(lex, t)| typed(lex, t))
        .to_vec();
        for values in [numbers, strings, times] {
            let keys: Vec<String> = values
                .iter()
                .map(|v| key_of(&ctx, &list(&v.to_term().to_string())))
                .collect();
            for (v, k) in values.iter().zip(&keys) {
                for (w, l) in values.iter().zip(&keys) {
                    let want = super::super::value::order_value_cmp(Some(v), Some(w));
                    assert_eq!(k.cmp(l), want, "{} and {}", v.to_term(), w.to_term());
                }
            }
        }
    }

    /// Comparing and sorting lists admit the elements that they decode and stop with the
    /// request.
    #[test]
    fn comparisons_of_lists_keep_to_the_request() {
        use std::sync::atomic::Ordering::Relaxed;
        let store = Store::in_memory(Default::default());
        let long = list(&format!("\"{}\"", "a".repeat(1 << 20)));
        let run: [fn(&Ctx, &Value) -> bool; 3] = [
            |ctx, v| cypher_equals(ctx, v, v).is_ok(),
            |ctx, v| compare_lists(ctx, v, v).is_ok(),
            |ctx, v| order_key(ctx, list_lex(v).unwrap()).is_ok(),
        ];
        for (i, f) in run.iter().enumerate() {
            let mut small = Ctx::new(store.snapshot());
            small.mem_limit = 1 << 20;
            assert!(!f(&small, &long), "{i}");
            assert!(small.check().is_err(), "{i}");
            assert_eq!(small.live_bytes(), 0, "{i}");

            let ctx = Ctx::new(store.snapshot());
            assert!(f(&ctx, &long), "{i}");
            assert_eq!(ctx.live_bytes(), 0, "{i}");

            let many = list(&vec![number("1", "integer"); 2_000].join(" "));
            assert!(f(&ctx, &many), "{i}");
            ctx.cancel.store(true, Relaxed);
            assert!(!f(&ctx, &many), "{i}");
        }
    }

    /// `IN` stops with the request among candidates that are each too short to reach a
    /// check of their own.
    #[test]
    fn a_search_through_many_short_lists_stops_with_the_request() {
        use std::cell::Cell;
        use std::sync::atomic::Ordering::Relaxed;
        const CANDIDATES: usize = 10_000;
        const STOP: usize = 3_000;
        let store = Store::in_memory(Default::default());
        let (one, two) = (number("1", "integer"), number("2", "integer"));
        for (x, other) in [
            (list(&one), list(&two)),
            (list(&one), list("")),
            (Value::Bool(true), Value::Bool(false)),
        ] {
            for stop in [None, Some(STOP)] {
                let ctx = Ctx::new(store.snapshot());
                let seen = Cell::new(0);
                let arg = |i: usize| -> EvalResult<Arg<'_>> {
                    seen.set(i);
                    if Some(i) == stop {
                        ctx.cancel.store(true, Relaxed);
                    }
                    Ok((if i == 0 { x.clone() } else { other.clone() }, None))
                };
                let found = call("cypherIn", CANDIDATES + 1, arg, &ctx);
                if stop.is_some() {
                    assert!(found.is_err(), "{x:?}");
                    assert!(seen.get() < STOP + 1024, "{x:?} saw {}", seen.get());
                } else {
                    let found = found.ok().map(|v| v.val);
                    assert!(matches!(found, Some(Val::V(Value::Bool(false)))), "{x:?}");
                    assert_eq!(seen.get(), CANDIDATES);
                }
                assert_eq!(ctx.live_bytes(), 0);
            }
        }
    }
}
