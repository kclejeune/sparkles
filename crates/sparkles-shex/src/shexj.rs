//! ShExJ: the JSON-LD syntax of ShEx 2.1, read and written by hand through
//! `serde_json::Value` (string-or-object value expressions, `max: -1`, literals as
//! objects and IRIs as strings, `shapes` with `id`s, 2.next `ShapeDecl` wrappers).

use crate::ast::*;
use crate::check::check_facets;
use crate::{ParseError, SchemaError};
use oxiri::Iri;
use serde_json::{Map, Number, Value};

/// The JSON-LD context of ShExJ.
pub const CONTEXT: &str = "http://www.w3.org/ns/shex.jsonld";

/// Is `text` a ShExJ schema (a JSON object with `"type": "Schema"`)? Tells a schema
/// posted as `application/json` from a request envelope.
pub fn is_shexj(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .is_ok_and(|v| v.get("type").and_then(|t| t.as_str()) == Some("Schema"))
}

/// Parse ShExJ. A JSON syntax error has its line and column; an error in the structure
/// names the JSON path of the offending member (`shapes[2].expression.min: …`), at line
/// 1, column 1.
pub fn from_shexj(json: &str) -> Result<Schema, ParseError> {
    from_shexj_with_base(json, None)
}

/// Parse ShExJ, resolving relative IRIs against `base`, imports included (as the
/// ShExC parser does, so an imported schema's own imports are relative to it).
pub fn from_shexj_with_base(json: &str, base: Option<&str>) -> Result<Schema, ParseError> {
    let v: Value = serde_json::from_str(json)
        .map_err(|e| ParseError::new(format!("invalid JSON: {e}"), e.line(), e.column()))?;
    let mut s = schema(&v).map_err(|(path, msg)| {
        let at = if path.is_empty() {
            String::new()
        } else {
            format!("{path}: ")
        };
        ParseError::new(format!("ShExJ: {at}{msg}"), 1, 1)
    })?;
    if let Some(b) = base {
        let base = Iri::parse(b.to_string())
            .map_err(|e| ParseError::new(format!("invalid base IRI <{b}>: {e}"), 1, 1))?;
        let mut r = Rebase {
            base: &base,
            err: None,
        };
        r.schema(&mut s);
        if let Some(e) = r.err {
            return Err(ParseError::new(format!("ShExJ: {e}"), 1, 1));
        }
        s.base = Some(b.to_string());
    }
    Ok(s)
}

/// Resolves the relative IRIs of a schema against a base.
struct Rebase<'b> {
    base: &'b Iri<String>,
    /// the first IRI that does not resolve
    err: Option<String>,
}

impl Rebase<'_> {
    fn iri(&mut self, iri: &mut String) {
        match self.base.resolve(iri) {
            Ok(r) => *iri = r.into_inner(),
            Err(e) => {
                self.err
                    .get_or_insert_with(|| format!("invalid IRI <{iri}>: {e}"));
            }
        }
    }

    fn label(&mut self, l: &mut Label) {
        if let Label::Iri(i) = l {
            self.iri(i);
        }
    }

    fn schema(&mut self, s: &mut Schema) {
        s.imports.iter_mut().for_each(|i| self.iri(i));
        for a in &mut s.start_acts {
            self.iri(&mut a.name);
        }
        if let Some(e) = &mut s.start {
            self.shape_expr(e);
        }
        for d in &mut s.shapes {
            self.label(&mut d.label);
            self.shape_expr(&mut d.expr);
        }
    }

    fn shape_expr(&mut self, e: &mut ShapeExpr) {
        match e {
            ShapeExpr::Or(v) | ShapeExpr::And(v) => v.iter_mut().for_each(|x| self.shape_expr(x)),
            ShapeExpr::Not(x) => self.shape_expr(x),
            ShapeExpr::Ref(l) => self.label(l),
            ShapeExpr::External => {}
            ShapeExpr::Nc(nc) => {
                if let Some(dt) = &mut nc.datatype {
                    self.iri(dt);
                }
                for v in nc.values.iter_mut().flatten() {
                    self.value(v);
                }
            }
            ShapeExpr::Shape(sh) => {
                sh.extends.iter_mut().for_each(|l| self.label(l));
                sh.extra.iter_mut().for_each(|p| self.iri(p));
                if let Some(t) = &mut sh.expression {
                    self.triple_expr(t);
                }
                self.acts_and_annotations(&mut sh.sem_acts, &mut sh.annotations);
            }
        }
    }

    fn value(&mut self, v: &mut ValueSetValue) {
        match v {
            ValueSetValue::Object(o) => self.object(o),
            ValueSetValue::IriStem(s) => self.iri(s),
            ValueSetValue::IriStemRange { stem, exclusions } => {
                if let Stem::Value(s) = stem {
                    self.iri(s);
                }
                for x in exclusions {
                    let (Exclusion::Value(i) | Exclusion::Stem(i)) = x;
                    self.iri(i);
                }
            }
            ValueSetValue::LiteralStem(_)
            | ValueSetValue::LiteralStemRange { .. }
            | ValueSetValue::Language(_)
            | ValueSetValue::LanguageStem(_)
            | ValueSetValue::LanguageStemRange { .. } => {}
        }
    }

    fn object(&mut self, o: &mut ObjectValue) {
        match o {
            ObjectValue::Iri(i) => self.iri(i),
            ObjectValue::Literal(l) => {
                if let Some(dt) = &mut l.datatype {
                    self.iri(dt);
                }
            }
        }
    }

    fn acts_and_annotations(&mut self, acts: &mut [SemAct], anns: &mut [Annotation]) {
        for a in acts {
            self.iri(&mut a.name);
        }
        for a in anns {
            self.iri(&mut a.predicate);
            self.object(&mut a.object);
        }
    }

    fn triple_expr(&mut self, t: &mut TripleExpr) {
        match t {
            TripleExpr::EachOf(g) | TripleExpr::OneOf(g) => {
                if let Some(id) = &mut g.id {
                    self.label(id);
                }
                g.exprs.iter_mut().for_each(|x| self.triple_expr(x));
                self.acts_and_annotations(&mut g.sem_acts, &mut g.annotations);
            }
            TripleExpr::Tc(tc) => {
                if let Some(id) = &mut tc.id {
                    self.label(id);
                }
                self.iri(&mut tc.predicate);
                if let Some(v) = &mut tc.value_expr {
                    self.shape_expr(v);
                }
                self.acts_and_annotations(&mut tc.sem_acts, &mut tc.annotations);
            }
            TripleExpr::Include(l) => self.label(l),
        }
    }
}

// ------------------------------------------------------------------- writing ------

/// Write ShExJ: the ShEx 2.1 form (`shapes` with `id`s), with a `ShapeDecl` wrapper
/// only for a declaration that is a bare reference (a string cannot carry an `id`) or
/// abstract. Lists that are empty and `Option`s that are `None` are left out.
///
/// A numeric bound is a JSON number of its exact value, as in the shexTest suite, which
/// writes `5.5E0` as `5.5`. The number is a 64-bit integer or a double here, and a bound of
/// another value is an error. JSON numbers have no datatype, so a double can read back as a
/// decimal. [`to_shexj_exact`] refuses such a bound.
pub fn to_shexj(schema: &Schema) -> Result<Value, SchemaError> {
    check_bounds(schema, json_number, "exact ShExJ number")?;
    let mut o = Map::new();
    o.insert("@context".into(), CONTEXT.into());
    o.insert("type".into(), "Schema".into());
    if !schema.imports.is_empty() {
        o.insert("imports".into(), schema.imports.clone().into());
    }
    put_list(&mut o, "startActs", &schema.start_acts, w_sem_act);
    if let Some(s) = &schema.start {
        o.insert("start".into(), w_shape_expr(s));
    }
    put_list(&mut o, "shapes", &schema.shapes, w_shape_decl);
    Ok(Value::Object(o))
}

/// [`to_shexj`], or an error for a bound that would read back as one that compares
/// differently. As a decimal, `1.5e3` compares differently with a node of more digits than a
/// double holds.
pub fn to_shexj_exact(schema: &Schema) -> Result<Value, SchemaError> {
    check_bounds(
        schema,
        same_number,
        "ShExJ number that reads back as the same bound",
    )?;
    to_shexj(schema)
}

/// An error that names the first numeric bound for which `number` has no JSON number.
fn check_bounds(
    schema: &Schema,
    number: fn(&NumericLiteral) -> Option<Number>,
    what: &str,
) -> Result<(), SchemaError> {
    for (name, bound) in schema.numeric_bounds() {
        if number(bound).is_none() {
            return Err(SchemaError::new(format!(
                "the {name} bound {} has no {what}; write the schema as ShExC or ShExR",
                bound.lexical()
            )));
        }
    }
    Ok(())
}

fn put_list<T>(o: &mut Map<String, Value>, key: &str, v: &[T], f: impl Fn(&T) -> Value) {
    if !v.is_empty() {
        o.insert(key.into(), Value::Array(v.iter().map(f).collect()));
    }
}

fn typed(t: &str) -> Map<String, Value> {
    let mut o = Map::new();
    o.insert("type".into(), t.into());
    o
}

fn w_shape_decl(d: &ShapeDecl) -> Value {
    let id = Value::from(d.label.to_shexj());
    match w_shape_expr(&d.expr) {
        Value::Object(mut o) if !d.is_abstract => {
            o.insert("id".into(), id);
            Value::Object(o)
        }
        expr => {
            let mut o = typed("ShapeDecl");
            o.insert("id".into(), id);
            if d.is_abstract {
                o.insert("abstract".into(), true.into());
            }
            o.insert("shapeExpr".into(), expr);
            Value::Object(o)
        }
    }
}

fn w_shape_expr(e: &ShapeExpr) -> Value {
    let o = match e {
        ShapeExpr::Ref(l) => return l.to_shexj().into(),
        ShapeExpr::Or(v) | ShapeExpr::And(v) => {
            let mut o = typed(if matches!(e, ShapeExpr::Or(_)) {
                "ShapeOr"
            } else {
                "ShapeAnd"
            });
            o.insert(
                "shapeExprs".into(),
                Value::Array(v.iter().map(w_shape_expr).collect()),
            );
            o
        }
        ShapeExpr::Not(x) => {
            let mut o = typed("ShapeNot");
            o.insert("shapeExpr".into(), w_shape_expr(x));
            o
        }
        ShapeExpr::External => typed("ShapeExternal"),
        ShapeExpr::Nc(nc) => w_node_constraint(nc),
        ShapeExpr::Shape(s) => {
            let mut o = typed("Shape");
            if !s.extends.is_empty() {
                o.insert(
                    "extends".into(),
                    Value::Array(s.extends.iter().map(|l| l.to_shexj().into()).collect()),
                );
            }
            if let Some(c) = s.closed {
                o.insert("closed".into(), c.into());
            }
            if !s.extra.is_empty() {
                o.insert("extra".into(), s.extra.clone().into());
            }
            if let Some(t) = &s.expression {
                o.insert("expression".into(), w_triple_expr(t));
            }
            put_list(&mut o, "semActs", &s.sem_acts, w_sem_act);
            put_list(&mut o, "annotations", &s.annotations, w_annotation);
            o
        }
    };
    Value::Object(o)
}

/// The JSON number of a bound's exact value, if serde_json holds it: the one that reads
/// back as the same bound where there is one.
fn json_number(n: &NumericLiteral) -> Option<Number> {
    same_number(n).or_else(|| {
        // `from_f64` takes finite numbers only
        let number = Number::from_f64(n.lexical().parse().ok()?)?;
        let exact = matches!(n, NumericLiteral::Double(_)) || {
            let value = ExactDecimal::parse(n.lexical());
            value.is_some() && value == ExactDecimal::parse(&number.to_string())
        };
        exact.then_some(number)
    })
}

/// The JSON number that reads back as the same bound, if there is one.
fn same_number(n: &NumericLiteral) -> Option<Number> {
    let integer = |s: &str| {
        let signed = s.parse::<i64>().map(Number::from);
        signed.or_else(|_| s.parse::<u64>().map(Number::from)).ok()
    };
    let t = n.lexical().strip_prefix('+').unwrap_or(n.lexical());
    if matches!(n, NumericLiteral::Integer(_))
        && let Some(number) = integer(t)
    {
        return Some(number);
    }
    // `from_f64` takes finite numbers only
    let double = t.parse().ok().and_then(Number::from_f64);
    if let Some(number) = double.filter(|m| read_number(m).same_bound(n)) {
        return Some(number);
    }
    match n {
        NumericLiteral::Double(_) => None,
        // a whole decimal such as `9007199254740993.0`, which a double rounds
        NumericLiteral::Integer(_) | NumericLiteral::Decimal(_) => {
            integer(&ExactDecimal::parse(t)?.whole()?)
        }
    }
}

fn w_numeric(n: &NumericLiteral) -> Value {
    Value::Number(json_number(n).expect("checked by to_shexj"))
}

fn w_node_constraint(nc: &NodeConstraint) -> Map<String, Value> {
    let mut o = typed("NodeConstraint");
    if let Some(k) = nc.node_kind {
        o.insert("nodeKind".into(), k.as_str().into());
    }
    let strings = [
        ("datatype", &nc.datatype),
        ("pattern", &nc.pattern),
        ("flags", &nc.flags),
    ];
    let ints = [
        ("length", nc.length),
        ("minlength", nc.min_length),
        ("maxlength", nc.max_length),
        ("totaldigits", nc.total_digits),
        ("fractiondigits", nc.fraction_digits),
    ];
    let nums = [
        ("mininclusive", &nc.min_inclusive),
        ("minexclusive", &nc.min_exclusive),
        ("maxinclusive", &nc.max_inclusive),
        ("maxexclusive", &nc.max_exclusive),
    ];
    for (k, v) in strings {
        if let Some(v) = v {
            o.insert(k.into(), v.clone().into());
        }
    }
    for (k, v) in ints {
        if let Some(v) = v {
            o.insert(k.into(), v.into());
        }
    }
    for (k, v) in nums {
        if let Some(v) = v {
            o.insert(k.into(), w_numeric(v));
        }
    }
    if let Some(values) = &nc.values {
        o.insert(
            "values".into(),
            Value::Array(values.iter().map(w_value).collect()),
        );
    }
    o
}

fn w_literal(l: &ObjectLiteral) -> Value {
    let mut o = Map::new();
    o.insert("value".into(), l.value.clone().into());
    if let Some(lang) = &l.language {
        o.insert("language".into(), lang.clone().into());
    }
    if let Some(dt) = &l.datatype {
        o.insert("type".into(), dt.clone().into());
    }
    Value::Object(o)
}

fn w_object(v: &ObjectValue) -> Value {
    match v {
        ObjectValue::Iri(i) => i.clone().into(),
        ObjectValue::Literal(l) => w_literal(l),
    }
}

fn w_stem(t: &str, stem: &str) -> Value {
    let mut o = typed(t);
    o.insert("stem".into(), stem.into());
    Value::Object(o)
}

fn w_range(t: &str, stem_type: &str, stem: &Stem, exclusions: &[Exclusion]) -> Value {
    let mut o = typed(t);
    o.insert(
        "stem".into(),
        match stem {
            Stem::Value(s) => s.clone().into(),
            Stem::Wildcard => Value::Object(typed("Wildcard")),
        },
    );
    o.insert(
        "exclusions".into(),
        Value::Array(
            exclusions
                .iter()
                .map(|x| match x {
                    Exclusion::Value(v) => v.clone().into(),
                    Exclusion::Stem(s) => w_stem(stem_type, s),
                })
                .collect(),
        ),
    );
    Value::Object(o)
}

fn w_value(v: &ValueSetValue) -> Value {
    match v {
        ValueSetValue::Object(o) => w_object(o),
        ValueSetValue::IriStem(s) => w_stem("IriStem", s),
        ValueSetValue::LiteralStem(s) => w_stem("LiteralStem", s),
        ValueSetValue::LanguageStem(s) => w_stem("LanguageStem", s),
        ValueSetValue::Language(l) => {
            let mut o = typed("Language");
            o.insert("languageTag".into(), l.clone().into());
            Value::Object(o)
        }
        ValueSetValue::IriStemRange { stem, exclusions } => {
            w_range("IriStemRange", "IriStem", stem, exclusions)
        }
        ValueSetValue::LiteralStemRange { stem, exclusions } => {
            w_range("LiteralStemRange", "LiteralStem", stem, exclusions)
        }
        ValueSetValue::LanguageStemRange { stem, exclusions } => {
            w_range("LanguageStemRange", "LanguageStem", stem, exclusions)
        }
    }
}

fn put_card(o: &mut Map<String, Value>, min: Option<u32>, max: Option<i64>) {
    if let Some(m) = min {
        o.insert("min".into(), m.into());
    }
    if let Some(m) = max {
        o.insert("max".into(), m.into());
    }
}

fn w_triple_expr(t: &TripleExpr) -> Value {
    let o = match t {
        TripleExpr::Include(l) => return l.to_shexj().into(),
        TripleExpr::EachOf(g) | TripleExpr::OneOf(g) => {
            let mut o = typed(if matches!(t, TripleExpr::EachOf(_)) {
                "EachOf"
            } else {
                "OneOf"
            });
            if let Some(id) = &g.id {
                o.insert("id".into(), id.to_shexj().into());
            }
            o.insert(
                "expressions".into(),
                Value::Array(g.exprs.iter().map(w_triple_expr).collect()),
            );
            put_card(&mut o, g.min, g.max);
            put_list(&mut o, "semActs", &g.sem_acts, w_sem_act);
            put_list(&mut o, "annotations", &g.annotations, w_annotation);
            o
        }
        TripleExpr::Tc(tc) => {
            let mut o = typed("TripleConstraint");
            if let Some(id) = &tc.id {
                o.insert("id".into(), id.to_shexj().into());
            }
            if let Some(i) = tc.inverse {
                o.insert("inverse".into(), i.into());
            }
            o.insert("predicate".into(), tc.predicate.clone().into());
            if let Some(v) = &tc.value_expr {
                o.insert("valueExpr".into(), w_shape_expr(v));
            }
            put_card(&mut o, tc.min, tc.max);
            put_list(&mut o, "semActs", &tc.sem_acts, w_sem_act);
            put_list(&mut o, "annotations", &tc.annotations, w_annotation);
            o
        }
    };
    Value::Object(o)
}

fn w_sem_act(a: &SemAct) -> Value {
    let mut o = typed("SemAct");
    o.insert("name".into(), a.name.clone().into());
    if let Some(c) = &a.code {
        o.insert("code".into(), c.clone().into());
    }
    Value::Object(o)
}

fn w_annotation(a: &Annotation) -> Value {
    let mut o = typed("Annotation");
    o.insert("predicate".into(), a.predicate.clone().into());
    o.insert("object".into(), w_object(&a.object));
    Value::Object(o)
}

// ------------------------------------------------------------------- reading ------

/// An error: the JSON path and the message.
type PathErr = (String, String);
type R<T> = Result<T, PathErr>;

fn fail<T>(path: &str, msg: impl Into<String>) -> R<T> {
    Err((path.to_string(), msg.into()))
}

fn member(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn object<'v>(v: &'v Value, path: &str) -> R<&'v Map<String, Value>> {
    v.as_object()
        .map_or_else(|| fail(path, "expected an object"), Ok)
}

fn string(v: &Value, path: &str) -> R<String> {
    v.as_str()
        .map_or_else(|| fail(path, "expected a string"), |s| Ok(s.to_string()))
}

fn array<'v>(v: &'v Value, path: &str) -> R<&'v [Value]> {
    v.as_array()
        .map_or_else(|| fail(path, "expected an array"), |a| Ok(a.as_slice()))
}

/// The members of an optional array, each converted.
fn list<T>(
    o: &Map<String, Value>,
    path: &str,
    key: &str,
    f: impl Fn(&Value, &str) -> R<T>,
) -> R<Vec<T>> {
    let Some(v) = o.get(key) else {
        return Ok(Vec::new());
    };
    let p = member(path, key);
    array(v, &p)?
        .iter()
        .enumerate()
        .map(|(i, x)| f(x, &format!("{p}[{i}]")))
        .collect()
}

fn opt_string(o: &Map<String, Value>, path: &str, key: &str) -> R<Option<String>> {
    o.get(key)
        .map(|v| string(v, &member(path, key)))
        .transpose()
}

fn opt_bool(o: &Map<String, Value>, path: &str, key: &str) -> R<Option<bool>> {
    o.get(key)
        .map(|v| {
            v.as_bool()
                .map_or_else(|| fail(&member(path, key), "expected true or false"), Ok)
        })
        .transpose()
}

fn opt_u64(o: &Map<String, Value>, path: &str, key: &str) -> R<Option<u64>> {
    o.get(key)
        .map(|v| {
            v.as_u64().map_or_else(
                || fail(&member(path, key), "expected a non-negative integer"),
                Ok,
            )
        })
        .transpose()
}

fn type_of<'v>(o: &'v Map<String, Value>, path: &str) -> R<&'v str> {
    match o.get("type") {
        Some(Value::String(t)) => Ok(t),
        Some(_) => fail(&member(path, "type"), "expected a string"),
        None => fail(path, "missing \"type\""),
    }
}

fn label(v: &Value, path: &str) -> R<Label> {
    Ok(Label::from_shexj(&string(v, path)?))
}

/// The members of ShEx 2.2 drafts that no published form kept are errors that name the
/// feature.
fn no_2_2(o: &Map<String, Value>, path: &str) -> R<()> {
    let key = "restricts";
    if let Some(v) = o.get(key)
        && *v != Value::Bool(false)
    {
        return fail(
            &member(path, key),
            format!("\"{key}\" is ShEx 2.2, which is not supported"),
        );
    }
    Ok(())
}

fn schema(v: &Value) -> R<Schema> {
    let o = object(v, "")?;
    if type_of(o, "")? != "Schema" {
        return fail("type", "expected \"Schema\"");
    }
    Ok(Schema {
        base: None,
        prefixes: Vec::new(),
        imports: list(o, "", "imports", string)?,
        start: o.get("start").map(|s| shape_expr(s, "start")).transpose()?,
        start_acts: list(o, "", "startActs", sem_act)?,
        shapes: list(o, "", "shapes", shape_decl)?,
    })
}

fn shape_decl(v: &Value, path: &str) -> R<ShapeDecl> {
    let o = object(v, path)?;
    let Some(id) = o.get("id") else {
        return fail(path, "a shape declaration needs an \"id\"");
    };
    let label = label(id, &member(path, "id"))?;
    let mut is_abstract = false;
    let expr = if type_of(o, path)? == "ShapeDecl" {
        no_2_2(o, path)?;
        is_abstract = opt_bool(o, path, "abstract")? == Some(true);
        let p = member(path, "shapeExpr");
        match o.get("shapeExpr") {
            Some(e) => shape_expr(e, &p)?,
            None => return fail(path, "missing \"shapeExpr\""),
        }
    } else {
        shape_expr_object(o, path)?
    };
    Ok(ShapeDecl {
        label,
        expr,
        is_abstract,
    })
}

fn shape_expr(v: &Value, path: &str) -> R<ShapeExpr> {
    match v {
        Value::String(s) => Ok(ShapeExpr::Ref(Label::from_shexj(s))),
        Value::Object(o) => {
            if o.contains_key("id") {
                return fail(
                    path,
                    "a nested shape expression cannot have an \"id\"; declare it in \"shapes\"",
                );
            }
            shape_expr_object(o, path)
        }
        _ => fail(path, "expected a shape expression (a label or an object)"),
    }
}

fn shape_exprs(o: &Map<String, Value>, path: &str) -> R<Vec<ShapeExpr>> {
    let v = list(o, path, "shapeExprs", shape_expr)?;
    if v.len() < 2 {
        return fail(
            &member(path, "shapeExprs"),
            "expected at least two shape expressions",
        );
    }
    Ok(v)
}

fn shape_expr_object(o: &Map<String, Value>, path: &str) -> R<ShapeExpr> {
    Ok(match type_of(o, path)? {
        "ShapeOr" => ShapeExpr::Or(shape_exprs(o, path)?),
        "ShapeAnd" => ShapeExpr::And(shape_exprs(o, path)?),
        "ShapeNot" => {
            let p = member(path, "shapeExpr");
            match o.get("shapeExpr") {
                Some(e) => ShapeExpr::Not(Box::new(shape_expr(e, &p)?)),
                None => return fail(path, "missing \"shapeExpr\""),
            }
        }
        "NodeConstraint" => {
            let nc = node_constraint(o, path)?;
            check_facets(&nc).or_else(|m| fail(path, m))?;
            ShapeExpr::Nc(Box::new(nc))
        }
        "Shape" => ShapeExpr::Shape(Box::new(shape(o, path)?)),
        "ShapeExternal" => ShapeExpr::External,
        "ShapeDecl" => return fail(path, "a ShapeDecl only appears in \"shapes\""),
        t => {
            return fail(
                &member(path, "type"),
                format!("unknown shape expression type \"{t}\""),
            );
        }
    })
}

fn node_kind(v: &Value, path: &str) -> R<NodeKind> {
    Ok(match string(v, path)?.as_str() {
        "iri" => NodeKind::Iri,
        "bnode" => NodeKind::BNode,
        "nonliteral" => NodeKind::NonLiteral,
        "literal" => NodeKind::Literal,
        k => return fail(path, format!("unknown node kind \"{k}\"")),
    })
}

/// A numeric facet bound: a JSON number, kept with its lexical form.
fn numeric(v: &Value, path: &str) -> R<NumericLiteral> {
    let Value::Number(n) = v else {
        return fail(path, "expected a number");
    };
    Ok(read_number(n))
}

fn read_number(n: &Number) -> NumericLiteral {
    let s = n.to_string();
    if n.is_i64() || n.is_u64() {
        NumericLiteral::Integer(s)
    } else if s.contains(['e', 'E']) {
        NumericLiteral::Double(s)
    } else {
        NumericLiteral::Decimal(s)
    }
}

fn node_constraint(o: &Map<String, Value>, path: &str) -> R<NodeConstraint> {
    let num = |key: &str| {
        o.get(key)
            .map(|v| numeric(v, &member(path, key)))
            .transpose()
    };
    Ok(NodeConstraint {
        node_kind: o
            .get("nodeKind")
            .map(|v| node_kind(v, &member(path, "nodeKind")))
            .transpose()?,
        datatype: opt_string(o, path, "datatype")?,
        length: opt_u64(o, path, "length")?,
        min_length: opt_u64(o, path, "minlength")?,
        max_length: opt_u64(o, path, "maxlength")?,
        pattern: opt_string(o, path, "pattern")?,
        flags: opt_string(o, path, "flags")?,
        min_inclusive: num("mininclusive")?,
        min_exclusive: num("minexclusive")?,
        max_inclusive: num("maxinclusive")?,
        max_exclusive: num("maxexclusive")?,
        total_digits: opt_u64(o, path, "totaldigits")?,
        fraction_digits: opt_u64(o, path, "fractiondigits")?,
        values: match o.get("values") {
            None => None,
            Some(_) => Some(list(o, path, "values", value_set_value)?),
        },
    })
}

fn object_literal(o: &Map<String, Value>, path: &str) -> R<ObjectLiteral> {
    let value = match o.get("value") {
        Some(v) => string(v, &member(path, "value"))?,
        None => return fail(path, "missing \"value\""),
    };
    let language = opt_string(o, path, "language")?;
    let datatype = opt_string(o, path, "type")?;
    if language.is_some() && datatype.is_some() {
        return fail(path, "a literal has a language or a datatype, not both");
    }
    Ok(ObjectLiteral {
        value,
        language,
        datatype,
    })
}

/// An IRI (a string) or a literal (an object with a `value`).
fn object_value(v: &Value, path: &str) -> R<ObjectValue> {
    match v {
        Value::String(s) => Ok(ObjectValue::Iri(s.clone())),
        Value::Object(o) => Ok(ObjectValue::Literal(object_literal(o, path)?)),
        _ => fail(path, "expected an IRI or a literal"),
    }
}

fn stem(o: &Map<String, Value>, path: &str) -> R<Stem> {
    let p = member(path, "stem");
    match o.get("stem") {
        Some(Value::String(s)) => Ok(Stem::Value(s.clone())),
        Some(Value::Object(w)) if type_of(w, &p)? == "Wildcard" => Ok(Stem::Wildcard),
        Some(_) => fail(&p, "expected a string or a Wildcard"),
        None => fail(path, "missing \"stem\""),
    }
}

fn stem_string(o: &Map<String, Value>, path: &str) -> R<String> {
    match o.get("stem") {
        Some(v) => string(v, &member(path, "stem")),
        None => fail(path, "missing \"stem\""),
    }
}

/// The exclusions of a stem range: values, or stems of type `stem_type`.
fn exclusions(o: &Map<String, Value>, path: &str, stem_type: &str) -> R<Vec<Exclusion>> {
    list(o, path, "exclusions", |v, p| match v {
        Value::String(s) => Ok(Exclusion::Value(s.clone())),
        Value::Object(x) => {
            // a literal exclusion may be written as an ObjectLiteral
            if x.contains_key("value") && !x.contains_key("type") {
                return Ok(Exclusion::Value(string(&x["value"], &member(p, "value"))?));
            }
            if type_of(x, p)? != stem_type {
                return fail(p, format!("expected a value or a {stem_type}"));
            }
            Ok(Exclusion::Stem(stem_string(x, p)?))
        }
        _ => fail(p, format!("expected a value or a {stem_type}")),
    })
}

fn value_set_value(v: &Value, path: &str) -> R<ValueSetValue> {
    let o = match v {
        Value::String(s) => return Ok(ValueSetValue::Object(ObjectValue::Iri(s.clone()))),
        Value::Object(o) => o,
        _ => return fail(path, "expected a value-set value"),
    };
    if o.contains_key("value") {
        return Ok(ValueSetValue::Object(ObjectValue::Literal(object_literal(
            o, path,
        )?)));
    }
    Ok(match type_of(o, path)? {
        "IriStem" => ValueSetValue::IriStem(stem_string(o, path)?),
        "LiteralStem" => ValueSetValue::LiteralStem(stem_string(o, path)?),
        "LanguageStem" => ValueSetValue::LanguageStem(stem_string(o, path)?),
        "Language" => match o.get("languageTag") {
            Some(t) => ValueSetValue::Language(string(t, &member(path, "languageTag"))?),
            None => return fail(path, "missing \"languageTag\""),
        },
        "IriStemRange" => ValueSetValue::IriStemRange {
            stem: stem(o, path)?,
            exclusions: exclusions(o, path, "IriStem")?,
        },
        "LiteralStemRange" => ValueSetValue::LiteralStemRange {
            stem: stem(o, path)?,
            exclusions: exclusions(o, path, "LiteralStem")?,
        },
        "LanguageStemRange" => ValueSetValue::LanguageStemRange {
            stem: stem(o, path)?,
            exclusions: exclusions(o, path, "LanguageStem")?,
        },
        t => {
            return fail(
                &member(path, "type"),
                format!("unknown value-set value type \"{t}\""),
            );
        }
    })
}

fn shape(o: &Map<String, Value>, path: &str) -> R<Shape> {
    no_2_2(o, path)?;
    Ok(Shape {
        extends: list(o, path, "extends", label)?,
        closed: opt_bool(o, path, "closed")?,
        extra: list(o, path, "extra", string)?,
        expression: o
            .get("expression")
            .map(|e| triple_expr(e, &member(path, "expression")))
            .transpose()?,
        sem_acts: list(o, path, "semActs", sem_act)?,
        annotations: list(o, path, "annotations", annotation)?,
    })
}

/// `min` and `max` of a triple expression.
fn card(o: &Map<String, Value>, path: &str) -> R<(Option<u32>, Option<i64>)> {
    let min = match o.get("min") {
        None => None,
        Some(v) => match v.as_u64().and_then(|m| u32::try_from(m).ok()) {
            Some(m) => Some(m),
            None => return fail(&member(path, "min"), "expected a non-negative integer"),
        },
    };
    let max = match o.get("max") {
        None => None,
        Some(v) => match v.as_i64() {
            Some(m) if m >= -1 => Some(m),
            _ => {
                return fail(
                    &member(path, "max"),
                    "expected -1 or a non-negative integer",
                );
            }
        },
    };
    if let (Some(lo), Some(hi)) = (min, max)
        && hi >= 0
        && i64::from(lo) > hi
    {
        return fail(path, format!("min {lo} is greater than max {hi}"));
    }
    Ok((min, max))
}

fn opt_label(o: &Map<String, Value>, path: &str) -> R<Option<Label>> {
    o.get("id")
        .map(|v| label(v, &member(path, "id")))
        .transpose()
}

fn triple_expr(v: &Value, path: &str) -> R<TripleExpr> {
    let o = match v {
        Value::String(s) => return Ok(TripleExpr::Include(Label::from_shexj(s))),
        Value::Object(o) => o,
        _ => return fail(path, "expected a triple expression (a label or an object)"),
    };
    let (min, max) = card(o, path)?;
    let t = type_of(o, path)?;
    Ok(match t {
        "EachOf" | "OneOf" => {
            let exprs = list(o, path, "expressions", triple_expr)?;
            if exprs.len() < 2 {
                return fail(
                    &member(path, "expressions"),
                    "expected at least two triple expressions",
                );
            }
            let g = Group {
                id: opt_label(o, path)?,
                exprs,
                min,
                max,
                sem_acts: list(o, path, "semActs", sem_act)?,
                annotations: list(o, path, "annotations", annotation)?,
            };
            if t == "EachOf" {
                TripleExpr::EachOf(g)
            } else {
                TripleExpr::OneOf(g)
            }
        }
        "TripleConstraint" => TripleExpr::Tc(TripleConstraint {
            id: opt_label(o, path)?,
            inverse: opt_bool(o, path, "inverse")?,
            predicate: match o.get("predicate") {
                Some(p) => string(p, &member(path, "predicate"))?,
                None => return fail(path, "missing \"predicate\""),
            },
            value_expr: o
                .get("valueExpr")
                .map(|e| shape_expr(e, &member(path, "valueExpr")).map(Box::new))
                .transpose()?,
            min,
            max,
            sem_acts: list(o, path, "semActs", sem_act)?,
            annotations: list(o, path, "annotations", annotation)?,
        }),
        t => {
            return fail(
                &member(path, "type"),
                format!("unknown triple expression type \"{t}\""),
            );
        }
    })
}

fn sem_act(v: &Value, path: &str) -> R<SemAct> {
    let o = object(v, path)?;
    Ok(SemAct {
        name: match o.get("name") {
            Some(n) => string(n, &member(path, "name"))?,
            None => return fail(path, "missing \"name\""),
        },
        code: opt_string(o, path, "code")?,
    })
}

fn annotation(v: &Value, path: &str) -> R<Annotation> {
    let o = object(v, path)?;
    Ok(Annotation {
        predicate: match o.get("predicate") {
            Some(p) => string(p, &member(path, "predicate"))?,
            None => return fail(path, "missing \"predicate\""),
        },
        object: match o.get("object") {
            Some(x) => object_value(x, &member(path, "object"))?,
            None => return fail(path, "missing \"object\""),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_schemas() {
        assert!(is_shexj(
            r#"{"@context": "http://www.w3.org/ns/shex.jsonld", "type": "Schema"}"#
        ));
        assert!(!is_shexj(r#"{"schema": "<S> {}", "map": "<n>@<S>"}"#));
        assert!(!is_shexj("PREFIX ex: <http://ex.org/> ex:S {}"));
    }

    #[test]
    fn reads_a_schema() {
        let s = from_shexj(
            r#"{
              "@context": "http://www.w3.org/ns/shex.jsonld",
              "type": "Schema",
              "imports": ["http://ex.org/common"],
              "startActs": [{"type": "SemAct", "name": "http://ex.org/x"}],
              "start": "http://ex.org/S",
              "shapes": [
                {"id": "http://ex.org/S", "type": "Shape", "closed": true,
                 "extra": ["http://ex.org/b"],
                 "expression": {"type": "EachOf", "expressions": [
                   {"type": "TripleConstraint", "id": "_:e", "predicate": "http://ex.org/a",
                    "inverse": true, "min": 0, "max": -1,
                    "valueExpr": {"type": "NodeConstraint", "datatype":
                      "http://www.w3.org/2001/XMLSchema#integer", "mininclusive": 4.5,
                      "maxexclusive": 10}},
                   "_:f"
                 ], "semActs": [{"type": "SemAct", "name": "http://shex.io/extensions/Test/",
                   "code": " print(o) "}]},
                 "annotations": [{"type": "Annotation", "predicate": "http://ex.org/note",
                   "object": {"value": "hi", "language": "en"}}]},
                {"type": "ShapeDecl", "id": "http://ex.org/T", "shapeExpr":
                  {"type": "ShapeOr", "shapeExprs": ["http://ex.org/S",
                    {"type": "NodeConstraint", "values": [
                      "http://ex.org/v", {"value": "1", "type": "http://www.w3.org/2001/XMLSchema#integer"},
                      {"type": "IriStemRange", "stem": {"type": "Wildcard"},
                       "exclusions": ["http://ex.org/x", {"type": "IriStem", "stem": "http://ex.org/y"}]},
                      {"type": "Language", "languageTag": "en"},
                      {"type": "LanguageStem", "stem": ""}
                    ]}]}},
                {"id": "http://ex.org/E", "type": "ShapeExternal"}
              ]
            }"#,
        )
        .unwrap();
        assert_eq!(s.imports, ["http://ex.org/common"]);
        assert_eq!(
            s.start,
            Some(ShapeExpr::Ref(Label::Iri("http://ex.org/S".into())))
        );
        assert_eq!(s.start_acts[0].code, None);
        assert_eq!(s.shapes.len(), 3);
        let ShapeExpr::Shape(sh) = &s.shapes[0].expr else {
            panic!()
        };
        assert_eq!(sh.closed, Some(true));
        assert_eq!(
            sh.annotations[0].object,
            ObjectValue::Literal(ObjectLiteral {
                value: "hi".into(),
                language: Some("en".into()),
                datatype: None,
            })
        );
        let Some(TripleExpr::EachOf(g)) = &sh.expression else {
            panic!()
        };
        assert_eq!(g.sem_acts[0].code.as_deref(), Some(" print(o) "));
        assert_eq!(g.exprs[1], TripleExpr::Include(Label::BNode("f".into())));
        let TripleExpr::Tc(tc) = &g.exprs[0] else {
            panic!()
        };
        assert_eq!(
            (tc.id.clone(), tc.inverse, tc.min, tc.max),
            (
                Some(Label::BNode("e".into())),
                Some(true),
                Some(0),
                Some(-1)
            )
        );
        let Some(ShapeExpr::Nc(nc)) = tc.value_expr.as_deref() else {
            panic!()
        };
        assert_eq!(
            nc.min_inclusive,
            Some(NumericLiteral::Decimal("4.5".into()))
        );
        assert_eq!(nc.max_exclusive, Some(NumericLiteral::Integer("10".into())));
        let ShapeExpr::Or(v) = &s.shapes[1].expr else {
            panic!()
        };
        let ShapeExpr::Nc(nc) = &v[1] else { panic!() };
        let vals = nc.values.as_ref().unwrap();
        assert_eq!(vals.len(), 5);
        assert_eq!(
            vals[2],
            ValueSetValue::IriStemRange {
                stem: Stem::Wildcard,
                exclusions: vec![
                    Exclusion::Value("http://ex.org/x".into()),
                    Exclusion::Stem("http://ex.org/y".into())
                ]
            }
        );
        assert_eq!(vals[4], ValueSetValue::LanguageStem(String::new()));
        assert_eq!(s.shapes[2].expr, ShapeExpr::External);
    }

    #[test]
    fn errors() {
        let e = from_shexj("{\n \"type\": ").unwrap_err();
        assert_eq!(e.line, 2);
        let e = from_shexj(r#"{"type": "Schema", "shapes": [{"id": "http://ex.org/S", "type": "Shape",
            "expression": {"type": "TripleConstraint", "predicate": "http://ex.org/p", "min": -2}}]}"#)
            .unwrap_err();
        assert_eq!(
            e.message,
            "ShExJ: shapes[0].expression.min: expected a non-negative integer"
        );
        let e = from_shexj(
            r#"{"type": "Schema", "shapes": [{"id": "http://ex.org/S",
            "type": "NodeConstraint", "datatype": "http://ex.org/dt", "mininclusive": 1}]}"#,
        )
        .unwrap_err();
        assert!(
            e.message.contains("not an XSD numeric datatype"),
            "{}",
            e.message
        );
        let e = from_shexj(
            r#"{"type": "Schema", "shapes": [{"type": "ShapeDecl",
            "id": "http://ex.org/S", "restricts": ["http://ex.org/T"],
            "shapeExpr": {"type": "Shape"}}]}"#,
        )
        .unwrap_err();
        assert!(e.message.contains("ShEx 2.2"), "{}", e.message);
        assert!(from_shexj(r#"{"type": "Shape"}"#).is_err());
    }

    #[test]
    fn relative_iris() {
        let json = r#"{"type": "Schema", "imports": ["common"], "shapes": [{"id": "S1",
            "type": "Shape", "expression": {"type": "TripleConstraint", "predicate": "p1",
            "valueExpr": {"type": "NodeConstraint", "values": ["o1", {"value": "x",
            "type": "dt"}]}}}, {"id": "_:b", "type": "ShapeAnd", "shapeExprs": ["S1",
            "http://ex.org/T"]}, {"id": "http://ex.org/T", "type": "Shape"}]}"#;
        let s = from_shexj_with_base(json, Some("http://ex.org/dir/s.json")).unwrap();
        let s2 = crate::shexc::parser::parse(
            "IMPORT <common> <S1> { <p1> [<o1> \"x\"^^<dt>] } _:b @<S1> AND @<http://ex.org/T> \
             <http://ex.org/T> {}",
            Some("http://ex.org/dir/s.json"),
        )
        .unwrap();
        assert_eq!(s.shapes, s2.shapes);
        assert_eq!(s.imports, s2.imports);
        assert_eq!(s.base.as_deref(), Some("http://ex.org/dir/s.json"));
        // without a base they are kept as written
        let s = from_shexj(json).unwrap();
        assert_eq!(s.shapes[0].label, Label::Iri("S1".into()));
        assert!(from_shexj_with_base(json, Some("not a base")).is_err());
    }

    /// ShExJ → AST → ShExJ gives back the document, key for key.
    #[test]
    fn writes_what_it_reads() {
        let doc: Value = serde_json::from_str(
            r#"{
          "@context": "http://www.w3.org/ns/shex.jsonld",
          "type": "Schema",
          "imports": ["http://ex.org/common"],
          "startActs": [{"type": "SemAct", "name": "http://ex.org/x"}],
          "start": {"type": "ShapeNot", "shapeExpr": "http://ex.org/S"},
          "shapes": [
            {"id": "http://ex.org/S", "type": "Shape", "closed": false,
             "extra": ["http://ex.org/b"],
             "expression": {"type": "OneOf", "id": "_:g", "min": 0, "max": -1, "expressions": [
               {"type": "TripleConstraint", "id": "_:e", "predicate": "http://ex.org/a",
                "inverse": true, "min": 2, "max": 5,
                "valueExpr": {"type": "NodeConstraint",
                  "datatype": "http://www.w3.org/2001/XMLSchema#decimal", "length": 3,
                  "minlength": 1, "maxlength": 9, "pattern": "^a/b$", "flags": "i",
                  "mininclusive": 4.5, "minexclusive": -2, "maxinclusive": 1e300,
                  "maxexclusive": 10, "totaldigits": 5, "fractiondigits": 2},
                "semActs": [{"type": "SemAct", "name": "http://ex.org/y", "code": " p(o) "}],
                "annotations": [{"type": "Annotation", "predicate": "http://ex.org/n",
                  "object": "http://ex.org/o"}]},
               "_:f",
               {"type": "EachOf", "expressions": [
                 {"type": "TripleConstraint", "predicate": "http://ex.org/c"},
                 {"type": "TripleConstraint", "predicate": "http://ex.org/d",
                  "valueExpr": {"type": "Shape"}}]}
             ]},
             "semActs": [{"type": "SemAct", "name": "http://ex.org/z"}],
             "annotations": [{"type": "Annotation", "predicate": "http://ex.org/note",
               "object": {"value": "hi", "language": "en"}}]},
            {"id": "_:t", "type": "ShapeOr", "shapeExprs": ["http://ex.org/S",
              {"type": "ShapeAnd", "shapeExprs": [
                {"type": "NodeConstraint", "values": []},
                {"type": "NodeConstraint", "values": [
                  "http://ex.org/v",
                  {"value": "1", "type": "http://www.w3.org/2001/XMLSchema#integer"},
                  {"value": "x"},
                  {"type": "IriStem", "stem": "http://ex.org/s"},
                  {"type": "IriStemRange", "stem": {"type": "Wildcard"},
                   "exclusions": ["http://ex.org/x", {"type": "IriStem", "stem": "http://ex.org/y"}]},
                  {"type": "LiteralStem", "stem": "ab"},
                  {"type": "LiteralStemRange", "stem": "a",
                   "exclusions": ["ab", {"type": "LiteralStem", "stem": "ac"}]},
                  {"type": "Language", "languageTag": "en"},
                  {"type": "LanguageStem", "stem": ""},
                  {"type": "LanguageStemRange", "stem": "en",
                   "exclusions": ["en-us", {"type": "LanguageStem", "stem": "en-gb"}]}
                ]}]}]},
            {"type": "ShapeDecl", "id": "http://ex.org/Alias", "shapeExpr": "http://ex.org/S"},
            {"id": "http://ex.org/E", "type": "ShapeExternal"}
          ]
        }"#,
        )
        .unwrap();
        let s = from_shexj(&doc.to_string()).unwrap();
        assert_eq!(to_shexj(&s).unwrap(), doc);
        // and the ShExC of it reads back to the same schema
        let c = crate::shexc::writer::write(&s);
        let again = crate::shexc::parser::parse(&c, None).unwrap_or_else(|e| panic!("{e}\n{c}"));
        let mut expected = doc.clone();
        // what ShExC cannot say: `closed: false`
        expected["shapes"][0]
            .as_object_mut()
            .unwrap()
            .remove("closed");
        assert_eq!(to_shexj(&again).unwrap(), expected, "\n{c}");
    }

    fn bounded(n: NumericLiteral) -> Schema {
        Schema {
            shapes: vec![ShapeDecl {
                is_abstract: false,
                label: Label::Iri("http://ex.org/S".into()),
                expr: ShapeExpr::Nc(Box::new(NodeConstraint {
                    min_inclusive: Some(n),
                    ..Default::default()
                })),
            }],
            ..Default::default()
        }
    }

    /// A bound is written with its exact value or refused, and the exact form is refused
    /// when its number reads back as another bound.
    #[test]
    fn numeric_bounds_are_exact_or_refused() {
        use NumericLiteral::{Decimal as D, Double as F, Integer as I};
        for (bound, json, same) in [
            (I("0".into()), "0", true),
            (I("+007".into()), "7", true),
            (
                I("-9223372036854775808".into()),
                "-9223372036854775808",
                true,
            ),
            (
                I("18446744073709551615".into()),
                "18446744073709551615",
                true,
            ),
            (D("4.50".into()), "4.5", true),
            (D("-0.1".into()), "-0.1", true),
            (D("5.0".into()), "5.0", true),
            (D(".5".into()), "0.5", true),
            // whole decimals that a double rounds or writes with an exponent
            (D("9007199254740993.0".into()), "9007199254740993", true),
            (D("-9007199254740993.".into()), "-9007199254740993", true),
            (
                D("18446744073709551615.00".into()),
                "18446744073709551615",
                true,
            ),
            (D("100000000000000000.0".into()), "100000000000000000", true),
            (F("1e300".into()), "1e+300", true),
            // their numbers read back as a decimal or as a double
            (F("1.5E3".into()), "1500.0", false),
            (F("0.1e0".into()), "0.1", false),
            (I("100000000000000000000".into()), "1e+20", false),
            (D("0.00000001".into()), "1e-8", false),
        ] {
            let s = bounded(bound.clone());
            let v = to_shexj(&s).unwrap();
            assert_eq!(
                v["shapes"][0]["mininclusive"].to_string(),
                json,
                "{bound:?}"
            );
            let again = from_shexj(&v.to_string()).unwrap();
            assert_eq!(to_shexj(&again).unwrap(), v);
            let back = again.numeric_bounds()[0].1;
            assert_eq!(back.same_bound(&bound), same, "{bound:?}");
            match to_shexj_exact(&s) {
                Ok(exact) => assert!(same && exact == v, "{bound:?}"),
                Err(e) => assert!(!same && e.to_string().contains(bound.lexical()), "{e}"),
            }
        }
        for bound in [
            I("100000000000000000001".into()),
            I("-9223372036854775809".into()),
            I("18446744073709551617".into()),
            D("0.1000000000000000000000001".into()),
            D("9007199254740993.5".into()),
            D("4.00000000000000000001".into()),
            D("18446744073709551617.0".into()),
            F("INF".into()),
        ] {
            let s = bounded(bound.clone());
            let e = to_shexj(&s).unwrap_err().to_string();
            assert!(
                e.contains("mininclusive") && e.contains(bound.lexical()),
                "{e}"
            );
            assert!(to_shexj_exact(&s).is_err());
        }
    }

    /// A trip through the exact ShExJ keeps the nodes that conform to a schema, or it is
    /// refused: as a decimal, the bound `1.5e3` would reject the node 1500.00000000000000000001.
    #[test]
    fn a_double_bound_does_not_become_a_decimal() {
        let schema = |bound: &str| {
            let text = format!("<http://ex.org/S> MAXINCLUSIVE {bound}");
            crate::Schema::parse_shexc(&text, None).unwrap()
        };
        let (double, decimal) = (schema("1.5e3"), schema("1500.0"));
        assert!(double.to_shexj_exact().is_err());
        // the standard form is the same for both, and reads back as the decimal
        let json = double.to_shexj().unwrap();
        assert_eq!(json, decimal.to_shexj_exact().unwrap());
        let back = crate::Schema::from_shexj(&json.to_string()).unwrap();
        assert_eq!(back.shapes, decimal.shapes);
        // the syntaxes that the error names keep the double
        let shexc = crate::Schema::parse_shexc(&double.to_shexc(), None).unwrap();
        let ttl = double.to_shexr_turtle_exact();
        let turtle = sparkles_core::io::RdfFormat::Turtle;
        let shexr = crate::Schema::from_shexr(&ttl, turtle, None).unwrap();
        for back in [shexc, shexr] {
            let bound = back.numeric_bounds()[0].1;
            assert!(bound.same_bound(double.numeric_bounds()[0].1), "{bound:?}");
        }
    }

    /// The bounds of every place a node constraint can stand are checked.
    #[test]
    fn nested_bounds_are_checked() {
        for text in [
            "start = MININCLUSIVE $n",
            "<http://e/S> NOT (IRI OR (BNODE AND MAXINCLUSIVE $n))",
            "<http://e/S> { <http://e/p> MINEXCLUSIVE $n }",
            "<http://e/S> { <http://e/p> . ; (<http://e/q> . | <http://e/r> { <http://e/p> MAXEXCLUSIVE $n }) }",
        ] {
            let parse = |n: &str| {
                crate::shexc::parser::parse(&text.replace("$n", n), None)
                    .unwrap_or_else(|e| panic!("{e}: {text}"))
            };
            assert!(to_shexj(&parse("1")).is_ok(), "{text}");
            assert!(to_shexj(&parse("100000000000000000001")).is_err(), "{text}");
        }
    }
}
