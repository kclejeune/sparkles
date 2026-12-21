//! Shape maps: the compact syntax (ShapeMap draft plus Jena's `BASE`/`PREFIX`
//! directives, commas, a trailing `.` and `a`), the JSON syntax, and the expansion of a
//! query map into a fixed map over the data graph.
//!
//! `SPARQL """…"""` selectors (an extension from other ShEx tools) are checked when the
//! map is parsed (a SELECT query that projects a variable, without SERVICE; its prefixes
//! and base are its own, none come from the map or the schema) and run on the data graph
//! when the map is expanded.

use crate::ir::PairKind;
use crate::{
    Association, CompiledSchema, NodeSelector, ParseError, PrefixMap, SchemaError, ShapeLabel,
    ShapeMap, ValidateOptions,
};
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{BlankNode, Literal, NamedNode, Term};
use rustc_hash::FxHashSet;
use spargebra::Query;
use spargebra::algebra::GraphPattern;
use spargebra::term::Variable;
use sparkles_core::id::{Id, Tag};
use sparkles_core::sparql::output::{OwnedTerm, SnapshotOutputRoot};
use sparkles_core::store::parse_bnode_label;
use sparkles_core::validation::DataGraph;
use std::time::Instant;

/// Parse the compact syntax (see [`ShapeMap::parse`]).
pub fn parse(text: &str, prefixes: &PrefixMap, base: Option<&str>) -> Result<ShapeMap, ParseError> {
    let mut p = Parser::new(text, prefixes.clone(), base);
    p.skip_bom();
    p.directives()?;
    let mut map = Vec::new();
    loop {
        p.ws();
        if p.at_end() {
            break;
        }
        if !map.is_empty() && p.eat(',') {
            p.ws();
        }
        map.push(p.association()?);
        p.ws();
        // Jena: an optional `.` after each association
        p.eat('.');
    }
    if map.is_empty() {
        return Err(p.error("expected a shape association"));
    }
    Ok(ShapeMap(map))
}

/// Parse the JSON syntax (see [`ShapeMap::from_json`]).
pub fn from_json(json: &str) -> Result<ShapeMap, ParseError> {
    let v: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| ParseError::new(e.to_string(), e.line(), e.column()))?;
    let at = |i: usize, msg: String| ParseError::new(format!("association {}: {msg}", i + 1), 1, 1);
    let serde_json::Value::Array(items) = v else {
        return Err(ParseError::new("a JSON shape map is an array", 1, 1));
    };
    let mut seen = FxHashSet::default();
    let mut map = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let field = |names: [&str; 2]| {
            names
                .iter()
                .find_map(|n| item.get(*n))
                .ok_or_else(|| at(i, format!("no \"{}\"", names[0])))
                .and_then(|v| {
                    v.as_str()
                        .ok_or_else(|| at(i, format!("\"{}\" is not a string", names[0])))
                })
        };
        let node = field(["node", "nodeSelector"])?;
        let shape = field(["shape", "shapeLabel"])?;
        let node = json_selector(node).map_err(|e| at(i, e.message))?;
        let shape = json_label(shape);
        if !seen.insert((node.clone(), shape.clone())) {
            return Err(at(i, "duplicate node and shape".to_string()));
        }
        map.push(Association { node, shape });
    }
    Ok(ShapeMap(map))
}

/// A node selector of a JSON map: compact term syntax, a `{…}` pattern, `SPARQL …`,
/// or a bare IRI (as in shexTest's map files).
fn json_selector(s: &str) -> Result<NodeSelector, ParseError> {
    let t = s.trim();
    let looks_compact = t.starts_with(['<', '"', '\'', '{', '_'])
        || t.starts_with(|c: char| c.is_ascii_digit() || c == '+' || c == '-')
        || t == "true"
        || t == "false"
        || t.get(..6).is_some_and(|k| k.eq_ignore_ascii_case("sparql"));
    if !looks_compact {
        return Ok(NodeSelector::Term(NamedNode::new_unchecked(t).into()));
    }
    let mut p = Parser::new(t, PrefixMap::new(), None);
    let n = p.selector()?;
    p.ws();
    if !p.at_end() {
        return Err(p.error("unexpected text after the node selector"));
    }
    Ok(n)
}

/// A shape label of a JSON map: `START`, `_:label`, or an IRI (with or without `<>`).
fn json_label(s: &str) -> ShapeLabel {
    let t = s.trim();
    if t.eq_ignore_ascii_case("start") || t.eq_ignore_ascii_case("@start") {
        return ShapeLabel::Start;
    }
    if let Some(b) = t.strip_prefix("_:") {
        return ShapeLabel::BNode(b.to_string());
    }
    let t = t
        .strip_prefix('<')
        .and_then(|t| t.strip_suffix('>'))
        .unwrap_or(t);
    ShapeLabel::Iri(t.to_string())
}

/// A compact shape-map parser over a text.
struct Parser<'a> {
    src: &'a str,
    pos: usize,
    prefixes: PrefixMap,
    base: Option<oxiri::Iri<String>>,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, prefixes: PrefixMap, base: Option<&str>) -> Parser<'a> {
        Parser {
            src,
            pos: 0,
            prefixes,
            base: base.and_then(|b| oxiri::Iri::parse(b.to_string()).ok()),
        }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn peek2(&self) -> Option<char> {
        self.rest().chars().nth(1)
    }

    fn at_end(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    /// An error at the current position (1-based line and column in characters).
    fn error(&self, msg: impl Into<String>) -> ParseError {
        self.error_at(self.pos, msg)
    }

    /// The 1-based line and column of a position.
    fn place(&self, pos: usize) -> (usize, usize) {
        let before = &self.src[..pos.min(self.src.len())];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        (line, column)
    }

    fn error_at(&self, pos: usize, msg: impl Into<String>) -> ParseError {
        let (line, column) = self.place(pos);
        let mut msg = msg.into();
        match self.src[pos.min(self.src.len())..].chars().next() {
            Some(c) => msg.push_str(&format!(", found '{c}'")),
            None => msg.push_str(", found the end of the text"),
        }
        ParseError::new(msg, line, column)
    }

    fn skip_bom(&mut self) {
        self.eat('\u{feff}');
    }

    /// Skip whitespace and comments (`# …`, `/* … */`).
    fn ws(&mut self) {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.bump();
                }
                Some('#') => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.bump();
                    }
                }
                Some('/') if self.peek2() == Some('*') => match self.rest()[2..].find("*/") {
                    Some(i) => self.pos += 2 + i + 2,
                    None => self.pos = self.src.len(),
                },
                _ => return,
            }
        }
    }

    /// A keyword (case-insensitive) followed by something that cannot continue a name.
    fn keyword(&mut self, kw: &str) -> bool {
        let r = self.rest();
        let ok = r.len() >= kw.len()
            && r.is_char_boundary(kw.len())
            && r[..kw.len()].eq_ignore_ascii_case(kw)
            && !r[kw.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':'));
        if ok {
            self.pos += kw.len();
        }
        ok
    }

    /// `BASE <iri>` and `PREFIX p: <iri>` (also `@base`/`@prefix` with a final `.`).
    fn directives(&mut self) -> Result<(), ParseError> {
        loop {
            self.ws();
            let turtle = self.peek() == Some('@')
                && (self.rest()[1..].to_ascii_lowercase().starts_with("base")
                    || self.rest()[1..].to_ascii_lowercase().starts_with("prefix"));
            if turtle {
                self.bump();
            }
            if self.keyword("base") {
                self.ws();
                let iri = self.iriref()?;
                self.base = Some(
                    oxiri::Iri::parse(iri.clone())
                        .map_err(|e| self.error(format!("invalid base IRI <{iri}>: {e}")))?,
                );
            } else if self.keyword("prefix") {
                self.ws();
                let start = self.pos;
                let name = self.pn_prefix();
                if !self.eat(':') {
                    return Err(self.error_at(start, "expected a prefix name ending in ':'"));
                }
                self.ws();
                let iri = self.iriref()?;
                self.prefixes.retain(|(p, _)| *p != name);
                self.prefixes.push((name, iri));
            } else {
                return Ok(());
            }
            if turtle {
                self.ws();
                if !self.eat('.') {
                    return Err(self.error("expected '.' after the directive"));
                }
            }
        }
    }

    fn association(&mut self) -> Result<Association, ParseError> {
        let node = self.selector()?;
        self.ws();
        let shape = self.shape_spec()?;
        Ok(Association { node, shape })
    }

    /// A node, a `{FOCUS p o}` / `{s p FOCUS}` pattern, or `SPARQL "…"`.
    fn selector(&mut self) -> Result<NodeSelector, ParseError> {
        self.ws();
        if self.eat('{') {
            return self.pattern();
        }
        let start = self.pos;
        if self.keyword("sparql") {
            self.ws();
            if !matches!(self.peek(), Some('"' | '\'')) {
                return Err(self.error("expected the query of a SPARQL selector as a string"));
            }
            let q = self.string()?;
            if let Err(m) = selector_query(&q) {
                let (line, column) = self.place(start);
                return Err(ParseError::new(m, line, column));
            }
            return Ok(NodeSelector::Sparql(q));
        }
        Ok(NodeSelector::Term(self.object_term()?))
    }

    fn pattern(&mut self) -> Result<NodeSelector, ParseError> {
        self.ws();
        let sel = if self.keyword("focus") {
            self.ws();
            let predicate = self.predicate()?;
            self.ws();
            let object = if self.underscore() {
                None
            } else {
                Some(self.object_term()?)
            };
            NodeSelector::Focus {
                subject: None,
                predicate,
                object,
                focus_is_subject: true,
            }
        } else {
            let subject = if self.underscore() {
                None
            } else {
                let start = self.pos;
                match self.object_term()? {
                    t @ (Term::NamedNode(_) | Term::BlankNode(_)) => Some(t),
                    _ => return Err(self.error_at(start, "expected FOCUS, '_' or a subject")),
                }
            };
            self.ws();
            let predicate = self.predicate()?;
            self.ws();
            if !self.keyword("focus") {
                return Err(self.error("expected FOCUS"));
            }
            NodeSelector::Focus {
                subject,
                predicate,
                object: None,
                focus_is_subject: false,
            }
        };
        self.ws();
        if !self.eat('}') {
            return Err(self.error("expected '}'"));
        }
        Ok(sel)
    }

    /// `_` as a wildcard (not the start of a blank node).
    fn underscore(&mut self) -> bool {
        if self.peek() == Some('_') && self.peek2() != Some(':') {
            self.bump();
            true
        } else {
            false
        }
    }

    fn predicate(&mut self) -> Result<NamedNode, ParseError> {
        if self.keyword("a") {
            return Ok(rdf::TYPE.into_owned());
        }
        let iri = self.iri()?;
        Ok(NamedNode::new_unchecked(iri))
    }

    /// `@<iri>`, `@prefix:name`, `@START`, `@_:label`.
    fn shape_spec(&mut self) -> Result<ShapeLabel, ParseError> {
        if !self.eat('@') {
            return Err(self.error("expected '@' and a shape label"));
        }
        self.ws();
        if self.keyword("start") {
            return Ok(ShapeLabel::Start);
        }
        if self.rest().starts_with("_:") {
            return Ok(ShapeLabel::BNode(self.bnode_label()?));
        }
        Ok(ShapeLabel::Iri(self.iri()?))
    }

    fn object_term(&mut self) -> Result<Term, ParseError> {
        match self.peek() {
            Some('"' | '\'') => self.literal(),
            Some('_') if self.peek2() == Some(':') => {
                Ok(BlankNode::new_unchecked(self.bnode_label()?).into())
            }
            Some(c) if c.is_ascii_digit() || matches!(c, '+' | '-' | '.') => self.number(),
            _ => {
                if self.keyword("true") {
                    return Ok(Literal::from(true).into());
                }
                if self.keyword("false") {
                    return Ok(Literal::from(false).into());
                }
                Ok(NamedNode::new_unchecked(self.iri()?).into())
            }
        }
    }

    fn bnode_label(&mut self) -> Result<String, ParseError> {
        self.pos += 2;
        let start = self.pos;
        while let Some(c) = self.peek() {
            let ok = c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
            if !ok {
                break;
            }
            self.bump();
        }
        while self.src[start..self.pos].ends_with('.') {
            self.pos -= 1;
        }
        if self.pos == start {
            return Err(self.error("expected a blank node label"));
        }
        Ok(self.src[start..self.pos].to_string())
    }

    /// An IRI: `<…>` or a prefixed name.
    fn iri(&mut self) -> Result<String, ParseError> {
        if self.peek() == Some('<') {
            return self.iriref();
        }
        let start = self.pos;
        let prefix = self.pn_prefix();
        if !self.eat(':') {
            return Err(self.error_at(start, "expected an IRI or a prefixed name"));
        }
        let local = self.pn_local()?;
        match self.prefixes.iter().rev().find(|(p, _)| *p == prefix) {
            Some((_, ns)) => Ok(format!("{ns}{local}")),
            None => Err(self.error_at(start, format!("undefined prefix '{prefix}:'"))),
        }
    }

    /// `<…>`, with `\u` escapes, resolved against the base.
    fn iriref(&mut self) -> Result<String, ParseError> {
        let start = self.pos;
        if !self.eat('<') {
            return Err(self.error("expected '<'"));
        }
        let mut s = String::new();
        loop {
            match self.bump() {
                Some('>') => break,
                Some('\\') => s.push(self.uchar()?),
                Some(c) if c <= ' ' || "<\"{}|^`".contains(c) => {
                    return Err(self.error_at(start, "invalid character in an IRI"));
                }
                Some(c) => s.push(c),
                None => return Err(self.error_at(start, "unterminated IRI")),
            }
        }
        match &self.base {
            Some(b) => b
                .resolve(&s)
                .map(|i| i.into_inner())
                .map_err(|e| self.error_at(start, format!("invalid IRI <{s}>: {e}"))),
            None => match oxiri::Iri::parse(s.clone()) {
                Ok(i) => Ok(i.into_inner()),
                Err(e) => Err(self.error_at(start, format!("invalid IRI <{s}>: {e}"))),
            },
        }
    }

    /// The rest of `\uXXXX` or `\UXXXXXXXX` (after the backslash).
    fn uchar(&mut self) -> Result<char, ParseError> {
        let n = match self.bump() {
            Some('u') => 4,
            Some('U') => 8,
            _ => return Err(self.error("expected \\u or \\U")),
        };
        let hex: String = self.rest().chars().take(n).collect();
        if hex.len() != n {
            return Err(self.error("invalid \\u escape"));
        }
        let c = u32::from_str_radix(&hex, 16)
            .ok()
            .and_then(char::from_u32)
            .ok_or_else(|| self.error("invalid \\u escape"))?;
        self.pos += n;
        Ok(c)
    }

    fn pn_prefix(&mut self) -> String {
        let start = self.pos;
        if self.peek().is_some_and(|c| c.is_alphabetic()) {
            while self
                .peek()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
            {
                self.bump();
            }
            while self.src[start..self.pos].ends_with('.') {
                self.pos -= 1;
            }
        }
        self.src[start..self.pos].to_string()
    }

    /// The local part of a prefixed name, with `\` escapes and `%HH` kept as written.
    fn pn_local(&mut self) -> Result<String, ParseError> {
        let mut s = String::new();
        loop {
            match self.peek() {
                Some(c) if c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.') => {
                    self.bump();
                    s.push(c);
                }
                Some('%') => {
                    self.bump();
                    s.push('%');
                    for _ in 0..2 {
                        match self.bump() {
                            Some(h) if h.is_ascii_hexdigit() => s.push(h),
                            _ => return Err(self.error("invalid %-escape in a prefixed name")),
                        }
                    }
                }
                Some('\\') => {
                    self.bump();
                    match self.bump() {
                        Some(c) if "_~.-!$&'()*+,;=/?#@%".contains(c) => s.push(c),
                        _ => return Err(self.error("invalid escape in a prefixed name")),
                    }
                }
                _ => break,
            }
        }
        // a final '.' ends the association, not the name
        while s.ends_with('.') {
            s.pop();
            self.pos -= 1;
        }
        Ok(s)
    }

    /// A string in any of the four quote forms, unescaped.
    fn string(&mut self) -> Result<String, ParseError> {
        let start = self.pos;
        let q = self.bump().unwrap_or('"');
        let long = self.rest().starts_with(&format!("{q}{q}"));
        if long {
            self.pos += 2;
        }
        let mut s = String::new();
        loop {
            if long {
                let three: String = [q; 3].iter().collect();
                if self.rest().starts_with(&three) && !self.rest()[3..].starts_with(q) {
                    self.pos += 3;
                    return Ok(s);
                }
            }
            match self.bump() {
                None => return Err(self.error_at(start, "unterminated string")),
                Some(c) if c == q && !long => return Ok(s),
                Some('\n' | '\r') if !long => {
                    return Err(self.error_at(start, "unterminated string"));
                }
                Some('\\') => match self.peek() {
                    Some('u' | 'U') => s.push(self.uchar()?),
                    Some(e) => {
                        self.bump();
                        s.push(match e {
                            't' => '\t',
                            'b' => '\u{8}',
                            'n' => '\n',
                            'r' => '\r',
                            'f' => '\u{c}',
                            '"' | '\'' | '\\' => e,
                            _ => return Err(self.error("invalid escape in a string")),
                        });
                    }
                    None => return Err(self.error_at(start, "unterminated string")),
                },
                Some(c) => s.push(c),
            }
        }
    }

    /// A string with an optional language tag or datatype. `"x"@en@ex:S` is a
    /// language-tagged literal; in `"x"@ex:S` and `"x"@START` the `@` starts the shape
    /// label.
    fn literal(&mut self) -> Result<Term, ParseError> {
        let value = self.string()?;
        if self.rest().starts_with("^^") {
            self.pos += 2;
            let dt = self.iri()?;
            return Ok(Literal::new_typed_literal(value, NamedNode::new_unchecked(dt)).into());
        }
        if self.peek() == Some('@') {
            let r = &self.rest()[1..];
            let len = r
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .unwrap_or(r.len());
            let tag = &r[..len];
            let next = r[len..].chars().next();
            let after = r[len..].trim_start();
            // a prefixed name, or START not followed by the label
            let label = matches!(next, Some(':' | '_' | '.'))
                || (tag.eq_ignore_ascii_case("start") && !after.starts_with(['@', '}']));
            if !tag.is_empty() && tag.starts_with(|c: char| c.is_ascii_alphabetic()) && !label {
                let tag = tag.to_string();
                self.pos += 1 + len;
                return Literal::new_language_tagged_literal(value, &tag)
                    .map(Term::from)
                    .map_err(|e| self.error(format!("invalid language tag @{tag}: {e}")));
            }
        }
        Ok(Literal::new_simple_literal(value).into())
    }

    /// An integer, decimal or double.
    fn number(&mut self) -> Result<Term, ParseError> {
        let start = self.pos;
        if matches!(self.peek(), Some('+' | '-')) {
            self.bump();
        }
        let digits = |p: &mut Parser<'_>| {
            let s = p.pos;
            while p.peek().is_some_and(|c| c.is_ascii_digit()) {
                p.bump();
            }
            p.pos - s
        };
        let int = digits(self);
        let mut frac = 0;
        if self.peek() == Some('.') && self.peek2().is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
            frac = digits(self);
        }
        let mut exp = false;
        if matches!(self.peek(), Some('e' | 'E')) {
            let save = self.pos;
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            if digits(self) > 0 {
                exp = true;
            } else {
                self.pos = save;
            }
        }
        if int + frac == 0 {
            return Err(self.error_at(start, "expected a node"));
        }
        let lex = &self.src[start..self.pos];
        let dt = if exp {
            xsd::DOUBLE
        } else if frac > 0 {
            xsd::DECIMAL
        } else {
            xsd::INTEGER
        };
        Ok(Literal::new_typed_literal(lex, dt).into())
    }
}

/// An association of the fixed map.
#[derive(Clone, Debug, PartialEq)]
pub struct FixedEntry {
    pub node: OwnedTerm,
    /// the node's store id (`None`: not in the store, so its neighbourhood is empty)
    pub id: Option<Id>,
    pub shape: ShapeLabel,
    pub kind: PairKind,
}

/// The pair kind of a shape label of a map.
pub fn label_kind(schema: &CompiledSchema, label: &ShapeLabel) -> Result<PairKind, SchemaError> {
    match label {
        ShapeLabel::Start => schema.ir().start.ok_or_else(|| {
            SchemaError::new("the shape map uses START, but the schema has no start shape")
        }),
        _ => {
            let l = label.as_shexj().unwrap_or_default();
            schema.label(&l).ok_or_else(|| {
                SchemaError::new(format!(
                    "the shape map uses {}, which the schema does not define",
                    match label {
                        ShapeLabel::BNode(b) => format!("_:{b}"),
                        _ => format!("<{l}>"),
                    }
                ))
            })
        }
    }
}

/// Check the query of a `SPARQL` selector, and parse it: a SELECT query that projects a
/// variable and has no SERVICE. It has no prefixes or base IRI but its own.
pub fn selector_query(q: &str) -> Result<Query, String> {
    let parsed = sparkles_core::sparql::parse_query(q, None, &[])
        .map_err(|e| format!("invalid SPARQL selector query: {e}"))?;
    let Query::Select { pattern, .. } = &parsed else {
        return Err("a SPARQL selector's query is a SELECT query".into());
    };
    if projected(pattern).is_empty() {
        return Err("a SPARQL selector's query projects no variable".into());
    }
    sparkles_core::sparql::check_no_service(&parsed)
        .map_err(|_| "SERVICE is not allowed in a SPARQL selector".to_string())?;
    Ok(parsed)
}

fn projected(p: &GraphPattern) -> &[Variable] {
    match p {
        GraphPattern::Project { variables, .. } => variables,
        GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. } => projected(inner),
        _ => &[],
    }
}

/// The nodes a `SPARQL` selector selects: the bindings of `?focus`, or of the first
/// projected variable, in the order of the solutions (unbound ones skipped), with their
/// store ids. The query's default graph is the data graph (and it has no named graphs);
/// it runs with the budgets of [`ValidateOptions::selector_query`], the validation's
/// cancel flag and what is left of its time, and never runs SERVICE. Timeouts,
/// cancellation and budgets are [`sparkles_core::Error`]s; other failures [`SchemaError`]s.
fn sparql_nodes(
    q: &str,
    data: &DataGraph,
    opts: &ValidateOptions,
    deadline: Option<Instant>,
    root: &SnapshotOutputRoot,
    mut node: impl FnMut(OwnedTerm, Option<Id>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let parsed = selector_query(q).map_err(SchemaError::new)?;
    let snap = &data.snap;
    let base = opts.selector_query.clone().unwrap_or_default();
    #[allow(deprecated)]
    let cancellation = crate::merge_cancellation(opts.cancel.as_ref(), opts.cancellation.as_ref());
    let qo = sparkles_core::sparql::QueryOptions {
        timeout: None,
        deadline: base
            .deadline
            .into_iter()
            .chain(opts.deadline)
            .chain(deadline)
            .min(),
        cancel: None,
        cancellation: match (&base.cancellation, &cancellation) {
            (Some(a), Some(b)) => Some(a.combine(b)),
            (a, b) => a.clone().or_else(|| b.clone()),
        },
        // The root owns the policy, and execute_selector supplies the dataset.
        graphs: None,
        default_graph_uris: Vec::new(),
        named_graph_uris: Vec::new(),
        default_graph_extra: Vec::new(),
        initial_bindings: Vec::new(),
        prefixes: Vec::new(),
        base_iri: None,
        allow_service: false,
        forbid_service: true,
        no_cache: true,
        ..base
    };
    let failed = |e: sparkles_core::Error| -> anyhow::Error {
        match e {
            sparkles_core::Error::Timeout
            | sparkles_core::Error::Cancelled
            | sparkles_core::Error::BudgetExceeded(_) => e.into(),
            e => SchemaError::new(format!("the SPARQL selector failed: {e}")).into(),
        }
    };
    let mut r = root.execute_selector(&parsed, &qo, data).map_err(failed)?;
    sparkles_core::sparql::select_star_order(q, &mut r).map_err(failed)?;
    let Some(col) = r
        .variables()
        .iter()
        .position(|v| v == "focus")
        .or((!r.variables().is_empty()).then_some(0))
    else {
        return Ok(());
    };
    for &id in r.table().column(col).expect("checked projected column") {
        let Some(t) = r.term(id).map_err(failed)? else {
            continue;
        };
        // values the query computed have no store ids, though the store may hold them
        let sid = if matches!(id.tag(), Tag::Local | Tag::Undef) {
            snap.lookup_term(t.as_term())
        } else {
            Some(id)
        };
        node(t, sid)?;
    }
    Ok(())
}

/// The fixed map of a query map: each selector expanded over the data graph, the
/// associations deduplicated per (node, label) in first-seen order; and the warnings
/// (blank-node labels that select nothing). A label the schema does not define, or
/// START without a start shape, is a [`crate::SchemaError`]. `SPARQL` selectors run as
/// [`sparql_nodes`] says, until `deadline`.
pub fn expand(
    map: &ShapeMap,
    data: &DataGraph,
    schema: &CompiledSchema,
    opts: &ValidateOptions,
    deadline: Option<Instant>,
) -> anyhow::Result<(Vec<FixedEntry>, Vec<String>)> {
    let root = output_root(&data.snap, opts, deadline)?;
    expand_in(map, data, schema, opts, deadline, &root, None)
}

// A single genuine original parent spans selectors, absent values and output nodes.
pub(crate) fn output_root(
    snap: &std::sync::Arc<sparkles_core::store::Snapshot>,
    opts: &ValidateOptions,
    deadline: Option<Instant>,
) -> sparkles_core::Result<SnapshotOutputRoot> {
    // Fixed process configuration, not one private options copy per selected node.
    static DEFAULT: std::sync::LazyLock<sparkles_core::sparql::QueryOptions> =
        std::sync::LazyLock::new(Default::default);
    let timed = opts
        .timeout
        .map(|timeout| {
            Instant::now()
                .checked_add(timeout)
                .ok_or_else(|| sparkles_core::Error::invalid("validation timeout overflow"))
        })
        .transpose()?;
    #[allow(deprecated)]
    SnapshotOutputRoot::new_with_controls(
        snap.clone(),
        opts.selector_query.as_ref().unwrap_or(&DEFAULT),
        deadline.into_iter().chain(opts.deadline).chain(timed).min(),
        None,
        crate::merge_cancellation(opts.cancel.as_ref(), opts.cancellation.as_ref()),
    )
}

pub(crate) fn expand_in(
    map: &ShapeMap,
    data: &DataGraph,
    schema: &CompiledSchema,
    opts: &ValidateOptions,
    deadline: Option<Instant>,
    root: &SnapshotOutputRoot,
    report_bytes: Option<&sparkles_core::validation::ReportBytes>,
) -> anyhow::Result<(Vec<FixedEntry>, Vec<String>)> {
    root.budget().check()?;
    let snap = &data.snap;
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    #[allow(
        clippy::mutable_key_type,
        reason = "OwnedTerm hashes and compares its immutable term, not its owner"
    )]
    let mut seen: FxHashSet<(OwnedTerm, ShapeLabel)> = FxHashSet::default();
    let limit = opts.max_results.filter(|_| !opts.only_nonconformant);
    let mut push = |out: &mut Vec<FixedEntry>,
                    node: OwnedTerm,
                    id: Option<Id>,
                    a: &Association,
                    kind: PairKind|
     -> anyhow::Result<()> {
        if seen.insert((node.clone(), a.shape.clone())) {
            if let Some(limit) = limit
                && out.len() >= limit
            {
                return Err(crate::TooManyResults { limit }.into());
            }
            if let Some(report) = report_bytes {
                report.admit(crate::engine::entry_bytes(&node, &a.shape))?;
            }
            out.push(FixedEntry {
                node,
                id,
                shape: a.shape.clone(),
                kind,
            });
        }
        Ok(())
    };
    for a in &map.0 {
        root.budget().check()?;
        let kind = label_kind(schema, &a.shape)?;
        match &a.node {
            NodeSelector::Term(Term::BlankNode(b)) => match parse_bnode_label(b.as_str()) {
                Some(id) => push(&mut out, root.budget().copy_term(b.as_ref().into())?, Some(id), a, kind)?,
                None => warnings.push(format!(
                    "the blank node _:{} selects nothing: only labels of stored blank nodes (_:b…) name nodes",
                    b.as_str()
                )),
            },
            NodeSelector::Term(t) => push(&mut out, root.budget().copy_term(t.as_ref())?, snap.lookup_term(t), a, kind)?,
            NodeSelector::Focus {
                subject,
                predicate,
                object,
                focus_is_subject,
            } => {
                let Some(p) = snap.lookup_iri(predicate.as_str()) else {
                    continue;
                };
                let fixed = |t: &Option<Term>| -> Option<Option<Id>> {
                    match t {
                        None => Some(None),
                        Some(Term::BlankNode(b)) => parse_bnode_label(b.as_str()).map(Some),
                        Some(t) => snap.lookup_term(t).map(Some),
                    }
                };
                let Some(fixed) = fixed(if *focus_is_subject { object } else { subject }) else {
                    continue;
                };
                root.scan_focus(data, p, fixed, *focus_is_subject, |id| -> anyhow::Result<()> {
                    let t = root.term(id)?.ok_or_else(|| sparkles_core::Error::invalid("missing ShEx selector term"))?;
                    push(&mut out, t, Some(id), a, kind)?;
                    Ok(())
                })?;
            }
            NodeSelector::Sparql(q) => {
                sparql_nodes(q, data, opts, deadline, root, |t, id| {
                    push(&mut out, t, id, a, kind)
                })?;
            }
        }
    }
    Ok((out, warnings))
}

/// The associations of `map` that select one of `nodes`, as a fixed map over `data`: for
/// each node in order, each association whose selector selects it, with the node in
/// place of the selector. A node selector selects the node it names, and a `{FOCUS p o}`
/// or `{s p FOCUS}` pattern the nodes with that triple in the data graph, each node
/// checked by itself so the cost follows `nodes` and not the data. `SPARQL` selectors are
/// left out. Duplicate (node, label) pairs appear once.
pub fn focus_map(map: &ShapeMap, nodes: &[Term], data: &DataGraph) -> anyhow::Result<ShapeMap> {
    let snap = &data.snap;
    let id_of = |t: &Term| -> Option<Id> {
        match t {
            Term::BlankNode(b) => parse_bnode_label(b.as_str()),
            t => snap.lookup_term(t),
        }
    };
    let mut out = Vec::new();
    let mut seen: FxHashSet<(Term, ShapeLabel)> = FxHashSet::default();
    for node in nodes {
        let nid = id_of(node);
        for a in &map.0 {
            let selected = match &a.node {
                NodeSelector::Term(t) => t == node,
                NodeSelector::Sparql(_) => false,
                NodeSelector::Focus {
                    subject,
                    predicate,
                    object,
                    focus_is_subject,
                } => {
                    let (Some(n), Some(p)) = (nid, snap.lookup_iri(predicate.as_str())) else {
                        continue;
                    };
                    let mut hit = false;
                    if *focus_is_subject {
                        match object {
                            None => data.scan_objects(n, p, |_| {
                                hit = true;
                                false
                            })?,
                            Some(o) => {
                                let Some(o) = id_of(o) else { continue };
                                data.scan_objects(n, p, |x| {
                                    hit = x == o;
                                    !hit
                                })?
                            }
                        }
                    } else {
                        match subject {
                            None => data.scan_subjects(p, n, |_| {
                                hit = true;
                                false
                            })?,
                            Some(s) => {
                                let Some(s) = id_of(s) else { continue };
                                data.scan_subjects(p, n, |x| {
                                    hit = x == s;
                                    !hit
                                })?
                            }
                        }
                    }
                    hit
                }
            };
            if selected && seen.insert((node.clone(), a.shape.clone())) {
                out.push(Association {
                    node: NodeSelector::Term(node.clone()),
                    shape: a.shape.clone(),
                });
            }
        }
    }
    Ok(ShapeMap(out))
}

#[cfg(test)]
#[path = "shapemap_tests.rs"]
mod tests;
