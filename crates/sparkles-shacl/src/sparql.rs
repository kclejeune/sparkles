//! SHACL-SPARQL (SHACL §5–6): `sh:sparql` constraints and SPARQL-based constraint
//! components (`sh:ConstraintComponent` with ASK / SELECT validators).
//!
//! Pre-binding (`$this`, `$value`, `$currentShape`, `$shapesGraph` and component
//! parameters) is done by substituting constants for the variables in the planner
//! (`Planner::subst`), so blank node focus nodes work too. `$PATH` is replaced
//! textually with the SPARQL form of the shape's path before parsing.

use crate::constraints::Charge;
use crate::nodeexpr::Expr;
use crate::path::{PropertyPath, append_checked};
use crate::shapes::{Constraint, G, ShapeId, Shapes};
use crate::validate::{Engine, Out, RPath};
use crate::vocab::{owl, sh};
use anyhow::{Context as _, Result, anyhow, bail};
use oxrdf::vocab::xsd;
use oxrdf::{Literal, NamedNode, NamedNodeRef, NamedOrBlankNodeRef, Term, TermRef};
use rustc_hash::FxHashSet;
use spargebra::Query;
use spargebra::algebra::GraphPattern;
use sparkles_core::id::{Id, Tag};
use sparkles_core::sparql::plan::{ActiveGraph, Planner};
use sparkles_core::sparql::table::{RetainedTable, Table};
use sparkles_core::sparql::{Ctx, cursor, depth, parse_query};
use std::sync::Arc;
use std::time::Instant;

/// Variables that may be pre-bound (and so must not be assigned by the query).
const PREBOUND: &[&str] = &["this", "value", "currentShape", "shapesGraph"];

/// An `sh:sparql` constraint.
#[derive(Clone, Debug)]
pub struct SparqlConstraint {
    /// the constraint node (`sh:sourceConstraint`)
    pub node: Term,
    /// query text after `$PATH` substitution
    pub query: String,
    pub(crate) parsed: Query,
    pub messages: Vec<Literal>,
}

/// A parameter of a SPARQL-based constraint component.
#[derive(Clone, Debug)]
pub struct Parameter {
    pub path: NamedNode,
    /// SPARQL variable name (local name of the path)
    pub var: String,
    pub optional: bool,
}

/// An ASK or SELECT validator.
#[derive(Clone, Debug)]
pub struct Validator {
    pub ask: bool,
    pub text: String,
    pub prefixes: Vec<(String, String)>,
    pub messages: Vec<Literal>,
}

/// A SPARQL-based constraint component declaration.
#[derive(Clone, Debug)]
pub struct SparqlComponent {
    pub iri: NamedNode,
    pub params: Vec<Parameter>,
    pub validator: Option<Validator>,
    pub node_validator: Option<Validator>,
    pub property_validator: Option<Validator>,
    pub messages: Vec<Literal>,
}

/// An instance of a SPARQL-based component in a shape.
#[derive(Clone, Debug)]
pub struct ComponentConstraint {
    pub component: Arc<SparqlComponent>,
    /// parameter variable → value
    pub bindings: Vec<(String, Term)>,
    pub(crate) parsed: Arc<Query>,
    pub(crate) ask: bool,
    pub(crate) messages: Arc<[Literal]>,
}

fn literal_text(t: &Term) -> Option<&str> {
    match t {
        Term::Literal(l) => Some(l.value()),
        _ => None,
    }
}

/// Prefix declarations reachable from the `sh:prefixes` values of `node`
/// (following `owl:imports`).
pub(crate) fn prefixes(
    g: &G<'_>,
    node: &Term,
    deadline: Option<Instant>,
) -> Result<Vec<(String, String)>> {
    let Some(node) = crate::shapes::as_subject(node) else {
        return Ok(Vec::new());
    };
    prefixes_with(g, node, deadline, &|_| Ok(()))
}

fn subject_ref(value: TermRef<'_>) -> Option<NamedOrBlankNodeRef<'_>> {
    match value {
        TermRef::NamedNode(n) => Some(n.into()),
        TermRef::BlankNode(b) => Some(b.into()),
        _ => None,
    }
}

// Traverse borrowed references. A shared declaration can be reached by many
// validators, each of which retains its own prefix strings.
fn prefixes_with(
    g: &G<'_>,
    node: NamedOrBlankNodeRef<'_>,
    deadline: Option<Instant>,
    admit: &Charge<'_>,
) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    let mut stack = Vec::new();
    let enqueue = |stack: &mut Vec<_>, node, predicate| -> Result<()> {
        for value in g.g.objects_for_subject_predicate(node, predicate) {
            crate::data::check_deadline(deadline)?;
            if let Some(subject) = subject_ref(value) {
                admit((4 * size_of::<NamedOrBlankNodeRef<'_>>()) as u64)?;
                stack.push(subject);
            }
        }
        Ok(())
    };
    enqueue(&mut stack, node, sh::PREFIXES)?;
    while let Some(p) = stack.pop() {
        crate::data::check_deadline(deadline)?;
        if !seen.insert(p) {
            continue;
        }
        for declaration in g.g.objects_for_subject_predicate(p, sh::DECLARE) {
            crate::data::check_deadline(deadline)?;
            let Some(d) = subject_ref(declaration) else {
                continue;
            };
            if let (Some(TermRef::Literal(pre)), Some(TermRef::Literal(ns))) = (
                g.g.object_for_subject_predicate(d, sh::PREFIX),
                g.g.object_for_subject_predicate(d, sh::NAMESPACE),
            ) {
                admit((4 * size_of::<String>() + pre.value().len() + ns.value().len()) as u64)?;
                out.push((pre.value().to_owned(), ns.value().to_owned()));
            }
        }
        enqueue(&mut stack, p, owl::IMPORTS)?;
    }
    Ok(out)
}

/// Whether `c` can continue a SPARQL variable name: `PN_CHARS_U`, a digit, `#x00B7`,
/// `[#x0300-#x036F]` or `[#x203F-#x2040]` of the SPARQL 1.1 grammar.
pub(crate) fn varname_char(c: char) -> bool {
    matches!(c,
        'A'..='Z' | 'a'..='z' | '0'..='9' | '_' | '\u{B7}'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{37D}'
        | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}' | '\u{203F}'..='\u{2040}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

/// Replace the `$PATH` placeholder (not `?PATH`, which is a normal variable) with a
/// SPARQL path. Only real tokens are replaced: the same text inside string literals,
/// IRIs or comments is left alone.
fn substitute_path(
    text: &str,
    path: Option<&PropertyPath>,
    deadline: Option<Instant>,
) -> Result<String> {
    substitute_path_with(text, path, deadline, &|_| Ok(()))
}

fn substitute_path_with(
    text: &str,
    path: Option<&PropertyPath>,
    deadline: Option<Instant>,
    admit: &Charge<'_>,
) -> Result<String> {
    admit(text.len() as u64)?;
    let check = || crate::data::check_deadline(deadline);
    check()?;
    let mut out = String::new();
    let Some(path) = path else {
        append_checked(&mut out, text, &check)?;
        return Ok(out);
    };
    let mut replacement: Option<String> = None;
    let b = text.as_bytes();
    let mut next_check = 4096;
    let mut poll = |position: usize| {
        if position >= next_check {
            check()?;
            next_check = position.saturating_add(4096);
        }
        Ok::<(), sparkles_core::Error>(())
    };
    // The ASCII delimiters below keep each pending output boundary on a UTF-8 boundary.
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        poll(i)?;
        match b[i] {
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    poll(i)?;
                    i += 1;
                }
            }
            q @ (b'"' | b'\'') => {
                let long = b[i..].starts_with(&[q, q, q]);
                let delim = if long { 3 } else { 1 };
                let mut j = i + delim;
                while j < b.len() {
                    poll(j)?;
                    if b[j] == b'\\' {
                        j += 2;
                    } else if b[j..].starts_with(&[q, q, q][..delim]) {
                        j += delim;
                        break;
                    } else if !long && b[j] == b'\n' {
                        break;
                    } else {
                        j += 1;
                    }
                }
                i = j.min(b.len());
            }
            // An IRI reference. A '<' followed by whitespace is the comparison operator.
            b'<' => {
                let mut j = i + 1;
                while let Some(&c) = b.get(j) {
                    poll(j)?;
                    if c == b'>'
                        || c <= b' '
                        || matches!(c, b'<' | b'"' | b'{' | b'}' | b'|' | b'^' | b'`')
                    {
                        break;
                    }
                    j += 1;
                }
                i = if b.get(j) == Some(&b'>') {
                    j + 1
                } else {
                    i + 1
                };
            }
            b'$' if b[i + 1..].starts_with(b"PATH")
                && !text[i + 5..].chars().next().is_some_and(varname_char) =>
            {
                let replacement = match &replacement {
                    Some(rendered) => rendered,
                    None => replacement.insert(path.to_sparql_checked(check)?),
                };
                append_checked(&mut out, &text[copied..i], &check)?;
                admit(replacement.len() as u64)?;
                append_checked(&mut out, replacement, &check)?;
                i += 5;
                copied = i;
            }
            _ => i += 1,
        }
    }
    append_checked(&mut out, &text[copied..], &check)?;
    check()?;
    Ok(out)
}

/// SHACL-SPARQL's additional constraints on prebound variables and operations.
fn check_pattern(root: &GraphPattern, prebound: Option<&[String]>) -> Result<()> {
    use GraphPattern as GP;
    let assigned = |v: &oxrdf::Variable| -> Result<()> {
        if prebound.is_some_and(|vars| vars.iter().any(|p| p == v.as_str())) {
            bail!(
                "the pre-bound variable ?{} must not be assigned with AS",
                v.as_str()
            );
        }
        Ok(())
    };
    sparkles_core::sparql::visit_graph_patterns(root, |pattern| {
        match pattern {
            GP::Service { .. } => bail!("SERVICE is not allowed in SHACL-SPARQL queries"),
            GP::Minus { .. } if prebound.is_some() => {
                bail!("MINUS is not allowed in SHACL-SPARQL queries")
            }
            GP::Values { variables, .. } => {
                let Some(vars) = prebound else {
                    return Ok(());
                };
                if let Some(v) = variables
                    .iter()
                    .find(|v| vars.iter().any(|p| p == v.as_str()))
                {
                    bail!(
                        "VALUES must not mention the pre-bound variable ?{}",
                        v.as_str()
                    );
                }
                bail!("VALUES is not allowed in SHACL-SPARQL queries");
            }
            GP::Extend { variable, .. } | GP::Assign { variable, .. } => {
                assigned(variable)?;
            }
            GP::Unfold {
                variable, second, ..
            } => {
                assigned(variable)?;
                if let Some(second) = second {
                    assigned(second)?;
                }
            }
            GP::Group { aggregates, .. } => {
                for (variable, _) in aggregates {
                    assigned(variable)?;
                }
            }
            _ => {}
        }
        Ok(())
    })
}

/// Node expressions use ordinary SPARQL forms, but never outbound SERVICE.
pub(crate) fn check_no_service(query: &Query) -> Result<()> {
    check_pattern(query_pattern(query), None)
}

fn query_pattern(q: &Query) -> &GraphPattern {
    match q {
        Query::Select { pattern, .. }
        | Query::Ask { pattern, .. }
        | Query::Construct { pattern, .. }
        | Query::Describe { pattern, .. } => pattern,
    }
}

fn check_gate_query(query: &Query) -> Result<()> {
    let dataset = match query {
        Query::Select { dataset, .. }
        | Query::Ask { dataset, .. }
        | Query::Construct { dataset, .. }
        | Query::Describe { dataset, .. } => dataset,
    };
    if dataset.is_some() {
        bail!("FROM and FROM NAMED are not allowed in the gate's SHACL profile");
    }
    sparkles_core::sparql::visit_graph_patterns(query_pattern(query), |pattern| match pattern {
        GraphPattern::Graph { .. } => {
            bail!("GRAPH is not allowed in the gate's SHACL profile");
        }
        GraphPattern::Service { .. } => {
            bail!("SERVICE is not allowed in SHACL-SPARQL queries");
        }
        _ => Ok(()),
    })
}

fn check_gate_validator(
    text: &str,
    prefixes: &[(String, String)],
    predicate: NamedNodeRef<'_>,
    property_path: &PropertyPath,
    deadline: Option<Instant>,
) -> Result<()> {
    crate::data::check_deadline(deadline)?;
    let parse = |text: &str| -> Result<Query> {
        crate::data::check_deadline(deadline)?;
        let query = parse_query(text, None, prefixes);
        crate::data::check_deadline(deadline)?;
        query.map_err(Into::into)
    };
    if predicate == sh::NODE_VALIDATOR {
        return check_gate_query(&parse(text)?);
    }
    let property = substitute_path(text, Some(property_path), deadline)?;
    if predicate == sh::PROPERTY_VALIDATOR {
        return check_gate_query(&parse(&property)?);
    }
    if property == text {
        return check_gate_query(&parse(text)?);
    }
    // A generic fallback can be used by either kind of shape. Check every
    // available syntax here. The instance still has to parse in its actual context.
    let node = parse(text);
    crate::data::check_deadline(deadline)?;
    let property = parse(&property);
    crate::data::check_deadline(deadline)?;
    match (node, property) {
        (Ok(node), Ok(property)) => {
            check_gate_query(&node)?;
            check_gate_query(&property)
        }
        (Ok(query), Err(_)) | (Err(_), Ok(query)) => check_gate_query(&query),
        (Err(error), Err(_)) => Err(error),
    }
}

/// Check component validators even when no shape supplies their parameters, and
/// SPARQL functions even when the shapes do not call them.
pub(crate) fn check_gate_declarations(g: &G<'_>, deadline: Option<Instant>) -> Result<()> {
    // A validator may be used by a property shape. Its path cannot introduce a
    // graph or a dataset clause, so one placeholder suffices for this preflight.
    let path = PropertyPath::Predicate(NamedNode::new_unchecked("urn:sparkles:shacl:path"));
    for predicate in [sh::VALIDATOR, sh::NODE_VALIDATOR, sh::PROPERTY_VALIDATOR] {
        for triple in g.g.triples_for_predicate(predicate) {
            crate::data::check_deadline(deadline)?;
            let component = Term::from(triple.subject.into_owned());
            if !g.is_instance_until(&component, sh::CONSTRAINT_COMPONENT, deadline)? {
                continue;
            }
            let validator = triple.object.into_owned();
            for p in [sh::ASK, sh::SELECT] {
                for query in g.values_until(&validator, p, deadline) {
                    let query = query?;
                    let text = literal_text(&query).ok_or_else(|| {
                        anyhow!("the validator of {component} needs a query literal")
                    })?;
                    let prefixes = prefixes(g, &validator, deadline)?;
                    check_gate_validator(text, &prefixes, predicate, &path, deadline)
                        .with_context(|| format!("validator of {component}"))?;
                }
            }
        }
    }
    for predicate in [sh::ASK, sh::SELECT] {
        for triple in g.g.triples_for_predicate(predicate) {
            crate::data::check_deadline(deadline)?;
            let function = Term::from(triple.subject.into_owned());
            if !g.is_instance_until(&function, sh::SPARQL_FUNCTION, deadline)? {
                continue;
            }
            let query = triple.object.into_owned();
            let text = literal_text(&query)
                .ok_or_else(|| anyhow!("the SPARQL function {function} needs a query literal"))?;
            check_gate_query(&parse_query(
                text,
                None,
                &prefixes(g, &function, deadline)?,
            )?)
            .with_context(|| format!("SPARQL function {function}"))?;
        }
    }
    Ok(())
}

/// Check the actual queries after compilation, including substituted paths and
/// expressions nested in targets, constraints or custom function bodies.
pub(crate) fn check_gate_queries(shapes: &Shapes, deadline: Option<Instant>) -> Result<()> {
    check_compiled_queries(shapes, deadline, check_gate_query)
}

pub(crate) fn check_compiled_queries(
    shapes: &Shapes,
    deadline: Option<Instant>,
    mut check: impl FnMut(&Query) -> Result<()>,
) -> Result<()> {
    for shape in &shapes.shapes {
        for constraint in &shape.constraints {
            crate::data::check_deadline(deadline)?;
            let query = match constraint {
                Constraint::Sparql(c) => &c.parsed,
                Constraint::Component(c) => &c.parsed,
                _ => continue,
            };
            check(query).with_context(|| format!("shape {}", shape.node))?;
        }
    }
    for (expr, node) in shapes.exprs.iter().zip(&shapes.expr_nodes) {
        crate::data::check_deadline(deadline)?;
        let query = match expr {
            Expr::Select(q) | Expr::SparqlExpr(q) => &q.query,
            Expr::SparqlFn { query, .. } | Expr::SparqlCall { query, .. } => query.as_ref(),
            _ => continue,
        };
        check(query).with_context(|| format!("node expression {node}"))?;
    }
    Ok(())
}

pub(crate) fn parse(
    text: &str,
    prefixes: &[(String, String)],
    prebound: &[String],
) -> Result<Query> {
    parse_with(text, prefixes, prebound, None)
}

fn parse_with(
    text: &str,
    prefixes: &[(String, String)],
    prebound: &[String],
    charge: Option<&Charge<'_>>,
) -> Result<Query> {
    let q = if let Some(admit) = charge {
        // Reserve the usual plan estimate and cap cumulative IRI expansion
        // at that reservation. The parser also copies the supplied prefix map.
        let bytes = text.len().saturating_mul(8).max(crate::rules::PARSED_QUERY);
        admit(bytes as u64)?;
        for (name, namespace) in prefixes {
            admit((4 * size_of::<String>() + name.len() + namespace.len()) as u64)?;
        }
        sparkles_core::sparql::parse_query_with_max_resolved_iri_bytes(text, None, prefixes, bytes)
    } else {
        parse_query(text, None, prefixes)
    }
    .map_err(|e| anyhow!("{e}"))
    .with_context(|| format!("invalid SHACL-SPARQL query:\n{text}"))?;
    check_pattern(query_pattern(&q), Some(prebound))?;
    Ok(q)
}

/// Parse an `sh:sparql` value (`None` if deactivated).
pub(crate) fn parse_sparql_constraint(
    g: &G<'_>,
    node: &Term,
    path: Option<&PropertyPath>,
    gate: bool,
    deadline: Option<Instant>,
) -> Result<Option<SparqlConstraint>> {
    let flags = g.objects_until(node, sh::DEACTIVATED, deadline)?;
    let deactivated = if gate {
        match flags.as_slice() {
            [] => false,
            [Term::Literal(l)]
                if l.datatype() == xsd::BOOLEAN
                    && matches!(l.value(), "true" | "false" | "1" | "0") =>
            {
                l.value() == "true"
            }
            _ => bail!("sh:deactivated must be a single xsd:boolean literal on {node}"),
        }
    } else {
        flags.iter().any(|t| literal_text(t) == Some("true"))
    };
    if deactivated {
        return Ok(None);
    }
    let Some(sel) = g.object(node, sh::SELECT) else {
        bail!("sh:sparql constraint {node} has no sh:select");
    };
    let text = literal_text(&sel).ok_or_else(|| anyhow!("sh:select must be a literal"))?;
    let query = substitute_path(text, path, deadline)?;
    let prebound: Vec<String> = PREBOUND.iter().map(|s| s.to_string()).collect();
    let prefixes = prefixes(g, node, deadline)?;
    crate::data::check_deadline(deadline)?;
    let parsed = parse(&query, &prefixes, &prebound);
    crate::data::check_deadline(deadline)?;
    let parsed = parsed?;
    if !matches!(parsed, Query::Select { .. }) {
        bail!("sh:select of {node} is not a SELECT query");
    }
    Ok(Some(SparqlConstraint {
        node: node.clone(),
        query,
        parsed,
        messages: g.literals_until(node, sh::MESSAGE, deadline)?,
    }))
}

fn local_name(iri: &str) -> &str {
    let i = iri.rfind(['#', '/', ':']).map_or(0, |i| i + 1);
    &iri[i..]
}

fn component_messages(
    g: &G<'_>,
    node: NamedOrBlankNodeRef<'_>,
    deadline: Option<Instant>,
    admit: &Charge<'_>,
) -> Result<Vec<Literal>> {
    let mut messages = Vec::new();
    for value in g.g.objects_for_subject_predicate(node, sh::MESSAGE) {
        crate::data::check_deadline(deadline)?;
        if let TermRef::Literal(message) = value {
            admit((2 * size_of::<Literal>() + binding_payload(value)) as u64)?;
            messages.push(message.into_owned());
        }
    }
    Ok(messages)
}

fn parse_validator(
    g: &G<'_>,
    node: NamedOrBlankNodeRef<'_>,
    deadline: Option<Instant>,
    admit: &Charge<'_>,
) -> Result<Option<Validator>> {
    let (ask, query) = match (
        g.g.object_for_subject_predicate(node, sh::ASK),
        g.g.object_for_subject_predicate(node, sh::SELECT),
    ) {
        (Some(a), _) => (true, a),
        (None, Some(s)) => (false, s),
        _ => return Ok(None),
    };
    let TermRef::Literal(text) = query else {
        return Ok(None);
    };
    admit(text.value().len() as u64)?;
    Ok(Some(Validator {
        ask,
        text: text.value().to_owned(),
        prefixes: prefixes_with(g, node, deadline, admit)?,
        messages: component_messages(g, node, deadline, admit)?,
    }))
}

/// All SPARQL-based constraint components declared in the shapes graph.
pub(crate) fn parse_components(
    g: &G<'_>,
    deadline: Option<Instant>,
    charge: Option<&Charge<'_>>,
) -> Result<Vec<Arc<SparqlComponent>>> {
    let admit = charge.unwrap_or(&|_| Ok(()));
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    for t in g.g.triples_for_predicate(sh::PARAMETER) {
        crate::data::check_deadline(deadline)?;
        let NamedOrBlankNodeRef::NamedNode(iri) = t.subject else {
            continue;
        };
        if iri.as_str().starts_with(crate::vocab::SH_NS) || seen.contains(&iri) {
            continue;
        }
        admit((4 * size_of::<NamedNodeRef<'_>>() + iri.as_str().len()) as u64)?;
        seen.insert(iri);
        let c = Term::NamedNode(iri.into_owned());
        if !g.is_instance_until(&c, sh::CONSTRAINT_COMPONENT, deadline)? {
            continue;
        }
        admit((size_of::<SparqlComponent>() + 4 * size_of::<usize>()) as u64)?;
        let mut params = Vec::new();
        for p in g.g.objects_for_subject_predicate(iri, sh::PARAMETER) {
            crate::data::check_deadline(deadline)?;
            let invalid_path = || anyhow!("parameter {p} of {c} has no IRI sh:path");
            let parameter = subject_ref(p).ok_or_else(invalid_path)?;
            let Some(TermRef::NamedNode(path)) =
                g.g.object_for_subject_predicate(parameter, sh::PATH)
            else {
                return Err(invalid_path());
            };
            let mut optional = false;
            for value in g.g.objects_for_subject_predicate(parameter, sh::OPTIONAL) {
                crate::data::check_deadline(deadline)?;
                if matches!(value, TermRef::Literal(l) if l.value() == "true") {
                    optional = true;
                    break;
                }
            }
            let var = local_name(path.as_str());
            admit((2 * size_of::<Parameter>() + var.len() + path.as_str().len()) as u64)?;
            params.push(Parameter {
                var: var.to_owned(),
                path: path.into_owned(),
                optional,
            });
        }
        let validator = |p| match g
            .g
            .object_for_subject_predicate(iri, p)
            .and_then(subject_ref)
        {
            Some(node) => parse_validator(g, node, deadline, admit),
            None => Ok(None),
        };
        let Term::NamedNode(component) = c else {
            unreachable!()
        };
        out.push(Arc::new(SparqlComponent {
            iri: component,
            params,
            validator: validator(sh::VALIDATOR)?,
            node_validator: validator(sh::NODE_VALIDATOR)?,
            property_validator: validator(sh::PROPERTY_VALIDATOR)?,
            messages: component_messages(g, iri.into(), deadline, admit)?,
        }));
    }
    Ok(out)
}

#[cfg(test)]
thread_local! {
    static EMBEDDED_PLANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_embedded_plans() -> usize {
    EMBEDDED_PLANS.replace(0)
}

#[cfg(test)]
thread_local! {
    static INSTANCE_CONVERSIONS_LEFT: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn observe_instance_conversion() {
    INSTANCE_CONVERSIONS_LEFT.with(|left| match left.get() {
        Some(0) => crate::data::set_deadline_checks_left(Some(0)),
        Some(n) => left.set(Some(n - 1)),
        None => {}
    });
}

// Inspect borrowed values so the first copy is the admitted binding itself.
fn binding_payload(value: TermRef<'_>) -> usize {
    match value {
        TermRef::NamedNode(n) => n.as_str().len(),
        TermRef::BlankNode(b) => b.as_str().len(),
        TermRef::Literal(l) => {
            l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
        }
        TermRef::Triple(t) => {
            let subject = match &t.subject {
                oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
            };
            size_of::<oxrdf::Triple>()
                + subject
                + t.predicate.as_str().len()
                + sparkles_core::access::preparation::term_heap_bytes(&t.object)
        }
    }
}

impl SparqlComponent {
    /// Instances of this component in shape `node` (one per combination of parameter
    /// values).
    pub(crate) fn instances(
        self: &Arc<Self>,
        g: &G<'_>,
        node: &Term,
        path: Option<&PropertyPath>,
        deadline: Option<Instant>,
        charge: Option<&Charge<'_>>,
    ) -> Result<Vec<ComponentConstraint>> {
        let admit = charge.unwrap_or(&|_| Ok(()));
        // Retain one axis per parameter, never the intermediate products. The
        // last parameter varies fastest, preserving the validator report order.
        let mut axes = Vec::new();
        for p in &self.params {
            crate::data::check_deadline(deadline)?;
            let mut vals = Vec::new();
            for val in crate::shapes::as_subject(node)
                .into_iter()
                .flat_map(|subject| g.g.objects_for_subject_predicate(subject, p.path.as_ref()))
            {
                crate::data::check_deadline(deadline)?;
                admit((2 * size_of::<(TermRef<'_>, usize)>()) as u64)?;
                let payload = charge.map_or(0, |_| binding_payload(val));
                vals.push((val, payload));
            }
            if vals.is_empty() {
                if p.optional {
                    continue;
                }
                return Ok(Vec::new());
            }
            admit(128)?;
            axes.push((&p.var, vals, 0usize));
        }
        let validator = if path.is_some() {
            self.property_validator.as_ref().or(self.validator.as_ref())
        } else {
            self.node_validator.as_ref().or(self.validator.as_ref())
        };
        let Some(validator) = validator else {
            return Ok(Vec::new());
        };
        // Each shape shares a single immutable plan and message set among
        // its instances. Admit the plan input before parsing and the handles
        // and binding storage before expanding each combination.
        admit((size_of::<Query>() + 256) as u64)?;
        let mut prebound: Vec<String> = PREBOUND.iter().map(|s| s.to_string()).collect();
        for p in &self.params {
            admit((2 * size_of::<String>() + p.var.len()) as u64)?;
            prebound.push(p.var.clone());
        }
        crate::data::check_deadline(deadline)?;
        let text = substitute_path_with(&validator.text, path, deadline, admit)?;
        let parsed = parse_with(&text, &validator.prefixes, &prebound, charge);
        crate::data::check_deadline(deadline)?;
        let parsed = Arc::new(parsed.with_context(|| format!("validator of {}", self.iri))?);
        let messages = if validator.messages.is_empty() {
            &self.messages
        } else {
            &validator.messages
        };
        for message in messages {
            crate::data::check_deadline(deadline)?;
            admit(
                (size_of::<Literal>()
                    + message.value().len()
                    + message.datatype().as_str().len()
                    + message.language().map_or(0, str::len)) as u64,
            )?;
        }
        let messages: Arc<[Literal]> = Arc::from(messages.as_slice());
        let mut instances = Vec::new();
        loop {
            #[cfg(test)]
            observe_instance_conversion();
            crate::data::check_deadline(deadline)?;
            admit(
                (3 * size_of::<ComponentConstraint>()
                    + 2 * size_of::<Constraint>()
                    + axes.len() * size_of::<(String, Term)>()) as u64,
            )?;
            let mut bindings = Vec::with_capacity(axes.len());
            for &(name, ref vals, index) in &axes {
                let (value, payload) = &vals[index];
                admit((name.len() + payload) as u64)?;
                bindings.push((name.clone(), value.into_owned()));
            }
            instances.push(ComponentConstraint {
                component: self.clone(),
                bindings,
                parsed: parsed.clone(),
                ask: validator.ask,
                messages: messages.clone(),
            });
            if !axes.iter_mut().rev().any(|(_, vals, index)| {
                *index = (*index + 1) % vals.len();
                *index != 0
            }) {
                break;
            }
        }
        Ok(instances)
    }
}

/// Replace `{$var}` / `{?var}` in message templates, propagating fallible lookups.
fn try_fill_template(
    msgs: &[Literal],
    lookup: &dyn Fn(&str) -> Result<Option<String>>,
) -> Result<Vec<Literal>> {
    static TEMPLATE_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\{[\$\?]([A-Za-z_][A-Za-z0-9_]*)\}").expect("valid regex")
    });
    let re = &*TEMPLATE_RE;
    let mut out = Vec::with_capacity(msgs.len());
    for m in msgs {
        let text = m.value();
        let mut rendered = String::with_capacity(text.len());
        let mut last = 0;
        for cap in re.captures_iter(text) {
            let full = cap.get(0).expect("full match");
            rendered.push_str(&text[last..full.start()]);
            match lookup(&cap[1])? {
                Some(val) => rendered.push_str(&val),
                None => rendered.push_str(full.as_str()),
            }
            last = full.end();
        }
        rendered.push_str(&text[last..]);
        out.push(match m.language() {
            Some(l) => Literal::new_language_tagged_literal_unchecked(rendered, l),
            None => Literal::new_simple_literal(rendered),
        });
    }
    Ok(out)
}

/// Replace `{$var}` / `{?var}` in message templates.
fn fill_template(msgs: &[Literal], lookup: &dyn Fn(&str) -> Option<String>) -> Vec<Literal> {
    try_fill_template(msgs, &|v| Ok(lookup(v))).expect("infallible template lookup")
}

fn display(t: &Term) -> String {
    match t {
        Term::Literal(l) => l.value().to_string(),
        Term::NamedNode(n) => n.as_str().to_string(),
        t => t.to_string(),
    }
}

/// Maximum focus/value rows injected per batched SHACL-SPARQL chunk.
pub(crate) const SPARQL_BATCH_CHUNK: usize = 32_768;

/// Minimum memory budget required to enable batched SHACL-SPARQL execution.
const MIN_SPARQL_BATCH_MEMORY: u64 = 64 * 1024;

/// Whether a SELECT constraint query is safe to evaluate in set-oriented batches over
/// `$this`, returning the rewritten pattern (with `$this` ensured in top-level `Project`
/// and any non-empty `Group`). Returns `(batched_pattern, this_projected)` where
/// `this_projected` records whether the user query originally projected `$this` (so a
/// synthetic `$this` routing column never leaks into `sh:message` templates). Returns
/// `None` for constructs that require per-focus execution (`ORDER BY`, `LIMIT`/`OFFSET`,
/// ungrouped aggregates, subqueries, `GRAPH`, `VALUES`, `MINUS`, `LATERAL`, `SERVICE`,
/// `UNFOLD`, property functions, or volatile/custom expressions).
pub(crate) fn prepare_batched_select(q: &Query) -> Option<(GraphPattern, bool)> {
    let Query::Select {
        dataset: None,
        pattern,
        ..
    } = q
    else {
        return None;
    };
    prepare_select_top(pattern, false, false)
}

fn prepare_select_top(
    gp: &GraphPattern,
    seen_project: bool,
    seen_group: bool,
) -> Option<(GraphPattern, bool)> {
    use GraphPattern as GP;
    match gp {
        GP::Distinct { inner } if !seen_project && !seen_group => {
            let (inner, this_projected) = prepare_select_top(inner, false, false)?;
            Some((
                GP::Distinct {
                    inner: Box::new(inner),
                },
                this_projected,
            ))
        }
        GP::Reduced { inner } if !seen_project && !seen_group => {
            let (inner, this_projected) = prepare_select_top(inner, false, false)?;
            Some((
                GP::Reduced {
                    inner: Box::new(inner),
                },
                this_projected,
            ))
        }
        GP::Project { inner, variables } if !seen_project && !seen_group => {
            let this_projected = variables.iter().any(|v| v.as_str() == "this");
            let mut vars = variables.clone();
            if !this_projected {
                vars.push(oxrdf::Variable::new_unchecked("this"));
            }
            let (inner, _) = prepare_select_top(inner, true, false)?;
            Some((
                GP::Project {
                    inner: Box::new(inner),
                    variables: vars,
                },
                this_projected,
            ))
        }
        GP::Filter { expr, inner } if !seen_group => {
            if !expr_is_batchable(expr) {
                return None;
            }
            let (inner, this_projected) = prepare_select_top(inner, seen_project, false)?;
            Some((
                GP::Filter {
                    expr: expr.clone(),
                    inner: Box::new(inner),
                },
                this_projected,
            ))
        }
        GP::Extend {
            inner,
            variable,
            expression,
        } if !seen_group => {
            if !expr_is_batchable(expression) {
                return None;
            }
            let (inner, this_projected) = prepare_select_top(inner, seen_project, false)?;
            Some((
                GP::Extend {
                    inner: Box::new(inner),
                    variable: variable.clone(),
                    expression: expression.clone(),
                },
                this_projected,
            ))
        }
        GP::Assign {
            inner,
            variable,
            expression,
        } if !seen_group => {
            if !expr_is_batchable(expression) {
                return None;
            }
            let (inner, this_projected) = prepare_select_top(inner, seen_project, false)?;
            Some((
                GP::Assign {
                    inner: Box::new(inner),
                    variable: variable.clone(),
                    expression: expression.clone(),
                },
                this_projected,
            ))
        }
        GP::Group {
            inner,
            variables,
            aggregates,
        } if !seen_group => {
            // Ungrouped aggregates (e.g. COUNT without GROUP BY) produce 1 row on an
            // empty focus match in per-focus mode, so they must fall back.
            if variables.is_empty() {
                return None;
            }
            for (_, agg) in aggregates {
                match agg {
                    spargebra::algebra::AggregateExpression::CountSolutions { .. } => {}
                    spargebra::algebra::AggregateExpression::FunctionCall {
                        name, expr, ..
                    } => {
                        if matches!(name, spargebra::algebra::AggregateFunction::Custom(_))
                            || !expr_is_batchable(expr)
                        {
                            return None;
                        }
                    }
                    spargebra::algebra::AggregateExpression::Call { .. }
                    | spargebra::algebra::AggregateExpression::Fold { .. } => return None,
                }
            }
            if !body_is_batchable(inner) {
                return None;
            }
            let mut vars = variables.clone();
            if !vars.iter().any(|v| v.as_str() == "this") {
                vars.insert(0, oxrdf::Variable::new_unchecked("this"));
            }
            Some((
                GP::Group {
                    inner: inner.clone(),
                    variables: vars,
                    aggregates: aggregates.clone(),
                },
                true,
            ))
        }
        other => {
            if !body_is_batchable(other) {
                return None;
            }
            Some((other.clone(), true))
        }
    }
}

/// Whether an ASK constraint validator is safe to evaluate in set-oriented batches over
/// `($this, $value)` (or `$value` alone when `$this` is unused). Returns `(batched_pattern,
/// uses_this)`.
pub(crate) fn prepare_batched_ask(q: &Query) -> Option<(GraphPattern, bool)> {
    let Query::Ask {
        dataset: None,
        pattern,
        ..
    } = q
    else {
        return None;
    };
    // `spargebra` wraps `ASK` bodies in a top-level `Project` via `build_select`.
    let inner = match pattern {
        GraphPattern::Project { inner, .. } => inner.as_ref(),
        other => other,
    };
    if !body_is_batchable(inner) {
        return None;
    }
    let uses_this = pattern_mentions_var(inner, "this");
    let vars = if uses_this {
        vec![
            oxrdf::Variable::new_unchecked("this"),
            oxrdf::Variable::new_unchecked("value"),
        ]
    } else {
        vec![oxrdf::Variable::new_unchecked("value")]
    };
    let is_pure_filter = matches!(
        inner,
        GraphPattern::Filter { inner, .. } if matches!(&**inner, GraphPattern::Bgp { patterns } if patterns.is_empty())
    );
    let projected = GraphPattern::Project {
        inner: Box::new(inner.clone()),
        variables: vars,
    };
    let wrapped = if is_pure_filter {
        projected
    } else {
        GraphPattern::Distinct {
            inner: Box::new(projected),
        }
    };
    Some((wrapped, uses_this))
}

/// Whether a SPARQL property path can match a zero-length path `(x, x)` without reading
/// any edge incident to `x`.
fn path_may_match_zero_length(path: &spargebra::algebra::PropertyPathExpression) -> bool {
    use spargebra::algebra::PropertyPathExpression as PP;
    match path {
        PP::ZeroOrMore(_) | PP::ZeroOrOne(_) => true,
        PP::Range { path, min, .. } => *min == 0 || path_may_match_zero_length(path),
        PP::Reverse(a) | PP::OneOrMore(a) => path_may_match_zero_length(a),
        PP::Alternative(a, b) => path_may_match_zero_length(a) || path_may_match_zero_length(b),
        PP::Sequence(a, b) => path_may_match_zero_length(a) && path_may_match_zero_length(b),
        PP::NamedNode(_) | PP::NegatedPropertySet(_) => false,
        _ => true,
    }
}

fn term_is_var(t: &spargebra::term::TermPattern, name: &str) -> bool {
    matches!(t, spargebra::term::TermPattern::Variable(v) if v.as_str() == name)
}

/// Whether `root` contains a zero-length property path directly anchored on `$this`.
/// For a focus node absent from the active graph (e.g. a local `sh:targetNode` or a node
/// only present in another named graph), SPARQL `ZeroLengthPath` matches `($this, $this)`
/// under constant pre-binding (`Planner::subst`), whereas joining a variable-endpoint path
/// scan with an injected `VALUES $this` table only enumerates graph nodes.
fn pattern_has_this_zero_length_path(root: &GraphPattern) -> bool {
    use GraphPattern as GP;
    let mut stack = vec![root];
    while let Some(gp) = stack.pop() {
        match gp {
            GP::Path {
                subject,
                path,
                object,
            } => {
                if path_may_match_zero_length(path)
                    && (term_is_var(subject, "this") || term_is_var(object, "this"))
                {
                    return true;
                }
            }
            GP::Join { left, right }
            | GP::Union { left, right }
            | GP::LeftJoin { left, right, .. } => {
                stack.push(left);
                stack.push(right);
            }
            GP::Filter { inner, .. } | GP::Extend { inner, .. } | GP::Assign { inner, .. } => {
                stack.push(inner)
            }
            _ => {}
        }
    }
    false
}

/// Whether a SHACL-AF CONSTRUCT rule query is pure and focus-separable across `$this`.
/// Returns the rewritten rule body pattern (preserving the top-level projection with `$this`
/// included) when safe to batch with an injected `$this` input table, or `None` when
/// per-focus execution is required (dataset clauses, graph templates, `ORDER BY`,
/// `LIMIT`/`OFFSET`, `GROUP BY`/aggregates, subqueries, `GRAPH`, `VALUES`, `MINUS`,
/// `LATERAL`, `SERVICE`, `UNFOLD`, property functions, zero-length paths directly on
/// `$this`, or volatile/custom expressions).
pub(crate) fn prepare_batched_construct(q: &Query) -> Option<GraphPattern> {
    let Query::Construct {
        dataset: None,
        graph_templates,
        pattern,
        ..
    } = q
    else {
        return None;
    };
    if !graph_templates.is_empty() {
        return None;
    }
    // `spargebra` wraps `CONSTRUCT` bodies in a top-level `Project` via `build_select`.
    // Preserve that projection (with `$this` ensured) so anonymous BGP blank-node variables
    // stay hidden identically to per-focus execution, while rejecting any nested `Project`
    // (subquery) inside `inner`.
    match pattern {
        GraphPattern::Project { inner, variables } => {
            if !body_is_batchable(inner) || pattern_has_this_zero_length_path(inner) {
                return None;
            }
            let mut vars = variables.clone();
            if !vars.iter().any(|v| v.as_str() == "this") {
                vars.push(oxrdf::Variable::new_unchecked("this"));
            }
            Some(GraphPattern::Project {
                inner: inner.clone(),
                variables: vars,
            })
        }
        other => (body_is_batchable(other) && !pattern_has_this_zero_length_path(other))
            .then(|| other.clone()),
    }
}

/// Map from outside-interned `Ctx` IDs back to the caller's original `DataGraph` `Id`s
/// for any `Tag::Local` focus nodes in a batched chunk.
pub(crate) type LocalFocusMap = rustc_hash::FxHashMap<Id, Id>;

/// Outcome of [`Engine::run_construct_batch`].
pub(crate) enum ConstructBatchOutcome {
    /// Every focus node in the slice was processed in batched chunks.
    Completed,
    /// Batching was ineligible (`0`) or hit a recoverable query budget on the chunk
    /// starting at `offset` (after releasing the batch context and parent reservations).
    FallbackFrom(usize),
}

fn body_is_batchable(root: &GraphPattern) -> bool {
    use GraphPattern as GP;
    let mut stack = vec![root];
    while let Some(gp) = stack.pop() {
        match gp {
            GP::Bgp { patterns } => {
                if !crate::memo::bgp_is_plain(patterns) {
                    return false;
                }
            }
            GP::Path { path, .. } => {
                if !crate::memo::path_is_plain(path) {
                    return false;
                }
            }
            GP::Join { left, right } | GP::Union { left, right } => {
                stack.push(left);
                stack.push(right);
            }
            GP::LeftJoin {
                left,
                right,
                expression,
            } => {
                if let Some(e) = expression
                    && !expr_is_batchable(e)
                {
                    return false;
                }
                stack.push(left);
                stack.push(right);
            }
            GP::Filter { expr, inner } => {
                if !expr_is_batchable(expr) {
                    return false;
                }
                stack.push(inner);
            }
            GP::Extend {
                inner, expression, ..
            }
            | GP::Assign {
                inner, expression, ..
            } => {
                if !expr_is_batchable(expression) {
                    return false;
                }
                stack.push(inner);
            }
            GP::Graph { .. }
            | GP::OrderBy { .. }
            | GP::Project { .. }
            | GP::Distinct { .. }
            | GP::Reduced { .. }
            | GP::Slice { .. }
            | GP::Group { .. }
            | GP::Values { .. }
            | GP::Service { .. }
            | GP::Minus { .. }
            | GP::Lateral { .. }
            | GP::SemiJoin { .. }
            | GP::AntiJoin { .. }
            | GP::Unfold { .. } => return false,
        }
    }
    true
}

fn expr_is_batchable(root: &spargebra::algebra::Expression) -> bool {
    use spargebra::algebra::Expression as E;
    let mut stack = vec![root];
    while let Some(e) = stack.pop() {
        match e {
            E::Exists(sub) => {
                if !body_is_batchable(sub) {
                    return false;
                }
            }
            E::Or(a, b)
            | E::And(a, b)
            | E::Equal(a, b)
            | E::SameTerm(a, b)
            | E::Greater(a, b)
            | E::GreaterOrEqual(a, b)
            | E::Less(a, b)
            | E::LessOrEqual(a, b)
            | E::Add(a, b)
            | E::Subtract(a, b)
            | E::Multiply(a, b)
            | E::Divide(a, b) => {
                stack.push(a);
                stack.push(b);
            }
            E::In(a, bs) => {
                stack.push(a);
                for b in bs {
                    stack.push(b);
                }
            }
            E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => stack.push(a),
            E::If(a, b, c) => {
                stack.push(a);
                stack.push(b);
                stack.push(c);
            }
            E::FunctionCall(f, args) => {
                if !crate::memo::function_is_pure(f) {
                    return false;
                }
                for a in args {
                    stack.push(a);
                }
            }
            E::Coalesce(args) => {
                for a in args {
                    stack.push(a);
                }
            }
            E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => {}
        }
    }
    true
}

fn pattern_mentions_var(root: &GraphPattern, name: &str) -> bool {
    use spargebra::algebra::{Expression as E, GraphPattern as GP};
    use spargebra::term::{NamedNodePattern, TermPattern};

    fn term_mentions(t: &TermPattern, name: &str) -> bool {
        match t {
            TermPattern::Variable(v) => v.as_str() == name,
            TermPattern::Triple(tp) => {
                term_mentions(&tp.subject, name)
                    || matches!(&tp.predicate, NamedNodePattern::Variable(v) if v.as_str() == name)
                    || term_mentions(&tp.object, name)
            }
            _ => false,
        }
    }

    enum Item<'a> {
        Pat(&'a GP),
        Expr(&'a E),
    }

    let mut stack = vec![Item::Pat(root)];
    while let Some(item) = stack.pop() {
        match item {
            Item::Pat(gp) => match gp {
                GP::Bgp { patterns } => {
                    for tp in patterns {
                        if term_mentions(&tp.subject, name)
                            || matches!(&tp.predicate, NamedNodePattern::Variable(v) if v.as_str() == name)
                            || term_mentions(&tp.object, name)
                        {
                            return true;
                        }
                    }
                }
                GP::Path {
                    subject, object, ..
                } => {
                    if term_mentions(subject, name) || term_mentions(object, name) {
                        return true;
                    }
                }
                GP::Join { left, right } | GP::Union { left, right } => {
                    stack.push(Item::Pat(left));
                    stack.push(Item::Pat(right));
                }
                GP::LeftJoin {
                    left,
                    right,
                    expression,
                } => {
                    stack.push(Item::Pat(left));
                    stack.push(Item::Pat(right));
                    if let Some(e) = expression {
                        stack.push(Item::Expr(e));
                    }
                }
                GP::Filter { expr, inner } => {
                    stack.push(Item::Pat(inner));
                    stack.push(Item::Expr(expr));
                }
                GP::Extend {
                    inner,
                    variable,
                    expression,
                }
                | GP::Assign {
                    inner,
                    variable,
                    expression,
                } => {
                    if variable.as_str() == name {
                        return true;
                    }
                    stack.push(Item::Pat(inner));
                    stack.push(Item::Expr(expression));
                }
                _ => return true,
            },
            Item::Expr(e) => match e {
                E::Variable(v) | E::Bound(v) => {
                    if v.as_str() == name {
                        return true;
                    }
                }
                E::Exists(sub) => stack.push(Item::Pat(sub)),
                E::Or(a, b)
                | E::And(a, b)
                | E::Equal(a, b)
                | E::SameTerm(a, b)
                | E::Greater(a, b)
                | E::GreaterOrEqual(a, b)
                | E::Less(a, b)
                | E::LessOrEqual(a, b)
                | E::Add(a, b)
                | E::Subtract(a, b)
                | E::Multiply(a, b)
                | E::Divide(a, b) => {
                    stack.push(Item::Expr(a));
                    stack.push(Item::Expr(b));
                }
                E::In(a, bs) => {
                    stack.push(Item::Expr(a));
                    for b in bs {
                        stack.push(Item::Expr(b));
                    }
                }
                E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => stack.push(Item::Expr(a)),
                E::If(a, b, c) => {
                    stack.push(Item::Expr(a));
                    stack.push(Item::Expr(b));
                    stack.push(Item::Expr(c));
                }
                E::FunctionCall(_, args) | E::Coalesce(args) => {
                    for a in args {
                        stack.push(Item::Expr(a));
                    }
                }
                E::NamedNode(_) | E::Literal(_) => {}
            },
        }
    }
    false
}

impl Engine<'_> {
    fn build_query_ctx(&self) -> Result<Ctx> {
        let defaults = sparkles_core::sparql::QueryOptions::default();
        let ctx = if let Some(opts) = self
            .query_limits
            .as_ref()
            .or_else(|| self.query_memory_parent.as_ref().map(|_| &defaults))
        {
            sparkles_core::sparql::validation_query_context_with_parent(
                self.data,
                sparkles_core::sparql::QueryOptions {
                    deadline: self.controls.deadline,
                    cancel: None,
                    cancellation: self.controls.cancellation.clone(),
                    max_rows: opts.max_rows,
                    max_memory_bytes: self
                        .query_memory
                        .into_iter()
                        .chain(opts.max_memory_bytes)
                        .min(),
                    max_rows_produced: opts.max_rows_produced,
                    work: opts.work.clone(),
                    graphs: self.graphs.clone(),
                    ..Default::default()
                },
                self.query_memory_parent.clone(),
            )?
        } else {
            let mut ctx = Ctx::new(self.data.snap.clone());
            ctx.use_cache = false;
            ctx.allow_service = false;
            ctx.forbid_service = true;
            ctx.deadline = self.controls.deadline;
            ctx.cancellation = self.controls.cancellation.clone();
            if let Some(m) = self.query_memory {
                ctx.mem_limit = ctx.mem_limit.min(m);
            }
            ctx.dataset.default = Some(self.data.sel.ids(&self.data.snap)?);
            sparkles_core::sparql::restrict_ctx(&mut ctx, self.graphs.as_ref())?;
            ctx
        };
        Ok(ctx)
    }

    /// Bounded chunk size for batched SHACL-SPARQL execution, or `None` when result, row,
    /// work, or memory limits require per-focus scalar execution to preserve exact scalar
    /// budget and error ordering semantics.
    pub(crate) fn sparql_batch_chunk(&self) -> Option<usize> {
        if self.has_result_cap() {
            return None;
        }
        if let Some(q) = &self.query_limits
            && (q.max_rows.is_some() || q.max_rows_produced.is_some() || q.work.is_some())
        {
            return None;
        }
        let mut chunk = SPARQL_BATCH_CHUNK;
        let mem = self
            .query_memory
            .into_iter()
            .chain(self.query_limits.as_ref().and_then(|q| q.max_memory_bytes))
            .min();
        if let Some(m) = mem {
            if m < MIN_SPARQL_BATCH_MEMORY {
                return None;
            }
            chunk = chunk.min(((m / 1024) as usize).max(32));
        }
        Some(chunk)
    }

    /// Convert a data-graph `Id` into a `Ctx` `Id` without decoding stored/inline terms.
    #[inline]
    fn to_ctx_id(&self, ctx: &Ctx, id: Id) -> Result<Id> {
        if id.tag() == Tag::Local {
            let term = self.term(id)?;
            Ok(ctx.intern_outside_term(&term))
        } else {
            Ok(id)
        }
    }

    fn bind_shape_constants(
        &self,
        si: ShapeId,
        ctx: &Ctx,
        planner: &mut Planner<'_>,
        extra: &[(String, Term)],
    ) {
        let shape = &self.shapes.shapes[si];
        let shape_id = ctx.intern_outside_term(&shape.node);
        planner.subst.insert(ctx.var("currentShape"), shape_id);
        if self.shapes.binds_shapes_graph {
            let g_iri = self
                .shapes
                .source_graph
                .as_deref()
                .unwrap_or(sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI);
            planner
                .subst
                .insert(ctx.var("shapesGraph"), ctx.graph_id(g_iri));
        }
        for (name, t) in extra {
            let id = match t {
                Term::NamedNode(g) if name == "shapesGraph" => ctx.graph_id(g.as_str()),
                t => ctx.intern_outside_term(t),
            };
            planner.subst.insert(ctx.var(name), id);
        }
    }

    /// Execute a parsed query with pre-bound variables.
    pub(crate) fn run_query(
        &self,
        q: &Query,
        binds: &[(&str, Term)],
    ) -> Result<(RetainedTable, Arc<Ctx>)> {
        let depth = depth::check_query(q)?;
        depth::with_stack(depth, || self.run_query_on(q, binds))
    }

    fn run_query_on(&self, q: &Query, binds: &[(&str, Term)]) -> Result<(RetainedTable, Arc<Ctx>)> {
        let ctx = self.build_query_ctx()?;
        let pattern = match q {
            Query::Ask { pattern, .. } => GraphPattern::Slice {
                inner: Box::new(pattern.clone()),
                start: 0,
                length: Some(1),
            },
            q => query_pattern(q).clone(),
        };
        let node = {
            let mut planner = Planner::new(&ctx);
            for (name, t) in binds {
                let id = match t {
                    Term::NamedNode(g) if *name == "shapesGraph" => ctx.graph_id(g.as_str()),
                    t => ctx.intern_outside_term(t),
                };
                planner.subst.insert(ctx.var(name), id);
            }
            planner.plan(&pattern, &ActiveGraph::Default, Vec::new())?
        };
        #[cfg(test)]
        EMBEDDED_PLANS.with(|plans| plans.set(plans.get() + 1));
        // A shared context pulls an ASK, a LIMIT and an EXISTS only to the rows they need.
        let ctx = ctx.into_shared();
        let (table, _) = cursor::collect_table(&ctx, &node)?;
        Ok((table, ctx))
    }

    /// Standard pre-bindings for a shape and focus node.
    fn base_bindings(&self, si: ShapeId, focus: Id) -> Result<Vec<(&'static str, Term)>> {
        let shape = &self.shapes.shapes[si];
        let mut b = vec![
            ("this", self.term(focus)?),
            ("currentShape", shape.node.clone()),
        ];
        if self.shapes.binds_shapes_graph {
            // the shapes graph is a graph of the store
            let g = match &self.shapes.source_graph {
                Some(iri) => Term::NamedNode(NamedNode::new_unchecked(iri.clone())),
                None => Term::NamedNode(NamedNode::new_unchecked(
                    sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI,
                )),
            };
            b.push(("shapesGraph", g));
        }
        Ok(b)
    }

    /// The term of a query result whose blank nodes are new in each query: a blank node
    /// the query made, rather than one of the store or one it was given, gets a label
    /// that starts with `tag`, which the caller makes unique per query. Blank nodes inside
    /// triple terms are renamed the same way.
    pub(crate) fn fresh_result_term(ctx: &Ctx, id: Id, tag: &str) -> Result<Option<Term>> {
        Ok(Self::result_term(ctx, id)?.map(|t| fresh_blank_nodes(ctx, t, tag)))
    }

    pub(crate) fn result_term(ctx: &Ctx, id: Id) -> Result<Option<Term>> {
        if id.is_undef() || id == Id::DEFAULT_GRAPH {
            return Ok(None);
        }
        match id.tag() {
            Tag::Undef | Tag::Special => {
                Err(sparkles_core::Error::invalid("invalid SHACL query result id").into())
            }
            _ => Ok(Some(ctx.term_checked(id)?.ok_or_else(|| {
                sparkles_core::Error::invalid("missing SHACL query result term")
            })?)),
        }
    }

    pub(crate) fn check_sparql(
        &self,
        si: ShapeId,
        c: &SparqlConstraint,
        focus: Id,
        out: &mut Out,
    ) -> Result<()> {
        let binds = self.base_bindings(si, focus)?;
        let (table, ctx) = self.run_query(&c.parsed, &binds)?;
        self.select_results(
            si,
            &table,
            &ctx,
            focus,
            &c.messages,
            Some(c.node.clone()),
            sh::SPARQL_CC.into_owned(),
            &[],
            out,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn select_results(
        &self,
        si: ShapeId,
        table: &Table,
        ctx: &Ctx,
        focus: Id,
        messages: &[Literal],
        source_constraint: Option<Term>,
        component: NamedNode,
        params: &[(String, Term)],
        out: &mut Out,
    ) -> Result<()> {
        if table.is_empty() {
            return Ok(());
        }
        let shape = &self.shapes.shapes[si];
        let col = |name: &str| table.col_of(ctx.var(name));
        let (c_value, c_path, c_msg, c_fail, c_this) = (
            col("value"),
            col("path"),
            col("message"),
            col("failure"),
            col("this"),
        );
        let focus_term = self.term(focus)?;
        for row in 0..table.len() {
            let get = |c: Option<usize>| -> Result<Option<Term>> {
                match c {
                    Some(c) => Self::result_term(ctx, table.get(row, c)),
                    None => Ok(None),
                }
            };
            if let Some(Term::Literal(l)) = get(c_fail)?
                && l.value() == "true"
            {
                bail!(
                    "SHACL-SPARQL constraint of shape {} reported a failure",
                    shape.node
                );
            }
            let this = get(c_this)?.unwrap_or_else(|| focus_term.clone());
            let value = get(c_value)?.or_else(|| shape.path.is_none().then(|| focus_term.clone()));
            let path = if shape.path.is_some() {
                RPath::Shape
            } else {
                match get(c_path)? {
                    Some(Term::NamedNode(p)) => RPath::Path(PropertyPath::Predicate(p)),
                    _ => RPath::None,
                }
            };
            let msgs = match get(c_msg)? {
                Some(Term::Literal(l)) => vec![l],
                _ => try_fill_template(messages, &|v| {
                    if let Some((_, t)) = params.iter().find(|(n, _)| n == v) {
                        return Ok(Some(display(t)));
                    }
                    let Some(c) = table.col_of(ctx.var(v)) else {
                        return Ok(None);
                    };
                    Ok(Self::result_term(ctx, table.get(row, c))?.map(|t| display(&t)))
                })?,
            };
            self.push(
                out,
                si,
                this,
                path,
                value,
                component.clone(),
                source_constraint.clone(),
                msgs,
                || format!("SPARQL SELECT constraint for {focus_term} returns a result"),
            )?;
            if out.stop() {
                return Ok(());
            }
        }
        Ok(())
    }

    pub(crate) fn check_component(
        &self,
        si: ShapeId,
        cc: &ComponentConstraint,
        focus: Id,
        values: &[Id],
        out: &mut Out,
    ) -> Result<()> {
        let mut binds = self.base_bindings(si, focus)?;
        for (n, t) in &cc.bindings {
            binds.push((n.as_str(), t.clone()));
        }
        let comp = cc.component.iri.clone();
        let param = |v: &str| {
            cc.bindings
                .iter()
                .find(|(n, _)| n == v)
                .map(|(_, t)| display(t))
        };
        if cc.ask {
            let shape = &self.shapes.shapes[si];
            for &v in values {
                let vt = self.term(v)?;
                let mut b = binds.clone();
                b.push(("value", vt.clone()));
                let (table, _) = self.run_query(&cc.parsed, &b)?;
                if table.is_empty() {
                    let msgs = fill_template(&cc.messages, &|name| {
                        if name == "value" {
                            return Some(display(&vt));
                        }
                        param(name)
                    });
                    let path = if shape.path.is_some() {
                        RPath::Shape
                    } else {
                        RPath::None
                    };
                    self.push(
                        out,
                        si,
                        self.term(focus)?,
                        path,
                        Some(vt.clone()),
                        comp.clone(),
                        None,
                        msgs,
                        || format!("SPARQL ASK constraint for {vt} returns false"),
                    )?;
                    if out.stop() {
                        return Ok(());
                    }
                }
            }
            Ok(())
        } else {
            let (table, ctx) = self.run_query(&cc.parsed, &binds)?;
            self.select_results(
                si,
                &table,
                &ctx,
                focus,
                &cc.messages,
                None,
                comp,
                &cc.bindings,
                out,
            )
        }
    }

    /// Evaluate an `sh:sparql` SELECT constraint in bounded sorted-`Id` chunks, compiling
    /// the query once per shape. Returns `Ok(false)` when the query or budget requires
    /// per-focus fallback.
    pub(crate) fn check_sparql_batch(
        &self,
        si: ShapeId,
        c: &SparqlConstraint,
        sorted_focus: &[Id],
        out: &mut Out,
    ) -> Result<bool> {
        self.run_select_batch(
            si,
            &c.parsed,
            sorted_focus,
            &c.messages,
            Some(&c.node),
            sh::SPARQL_CC.into_owned(),
            &[],
            out,
        )
    }

    /// Evaluate a SELECT `sh:ConstraintComponent` in bounded sorted-`Id` chunks, compiling
    /// the query once per shape. Returns `Ok(false)` when per-focus fallback is needed.
    pub(crate) fn check_component_select_batch(
        &self,
        si: ShapeId,
        cc: &ComponentConstraint,
        sorted_focus: &[Id],
        out: &mut Out,
    ) -> Result<bool> {
        debug_assert!(!cc.ask);
        self.run_select_batch(
            si,
            &cc.parsed,
            sorted_focus,
            &cc.messages,
            None,
            cc.component.iri.clone(),
            &cc.bindings,
            out,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_select_batch(
        &self,
        si: ShapeId,
        q: &Query,
        sorted_focus: &[Id],
        messages: &[Literal],
        source_constraint: Option<&Term>,
        component: NamedNode,
        params: &[(String, Term)],
        out: &mut Out,
    ) -> Result<bool> {
        if sorted_focus.len() < 2 {
            return Ok(false);
        }
        let Some(chunk_size) = self.sparql_batch_chunk() else {
            return Ok(false);
        };
        let Some((batched_pat, this_projected)) = prepare_batched_select(q) else {
            return Ok(false);
        };
        let depth = depth::check_query(q)?;
        depth::with_stack(depth, || {
            let mut fallback_from: Option<usize> = None;
            {
                let ctx = self.build_query_ctx()?;
                let v_this = ctx.var("this");
                let first_end = chunk_size.min(sorted_focus.len());
                let first_chunk = &sorted_focus[..first_end];
                let table0 = Arc::new(self.build_this_table(&ctx, v_this, first_chunk)?);
                let mut node = {
                    let mut planner = Planner::new(&ctx);
                    self.bind_shape_constants(si, &ctx, &mut planner, params);
                    match planner.plan_with_input_table(&batched_pat, &ActiveGraph::Default, table0)
                    {
                        Ok(n) => n,
                        Err(e) if is_recoverable_core_budget(&e) => return Ok(false),
                        Err(e) => return Err(e.into()),
                    }
                };
                #[cfg(test)]
                EMBEDDED_PLANS.with(|plans| plans.set(plans.get() + 1));
                let ctx = ctx.into_shared();

                // Chunk 0 — if batching itself hits a row/memory budget before emitting anything,
                // drop the batch context/plan and fall back cleanly to scalar per-focus execution.
                self.check_limits()?;
                let table = match cursor::collect_table(&ctx, &node) {
                    Ok((table, _)) => table,
                    Err(e) if is_recoverable_core_budget(&e) => return Ok(false),
                    Err(e) => return Err(e.into()),
                };
                self.select_results_batch(
                    si,
                    &table,
                    &ctx,
                    this_projected,
                    messages,
                    source_constraint,
                    &component,
                    params,
                    out,
                )?;
                drop(table);
                if out.stop() {
                    return Ok(true);
                }

                // Remaining chunks reuse the compiled plan without re-planning.
                let mut offset = first_end;
                while offset < sorted_focus.len() {
                    self.check_limits()?;
                    ctx.reset_rows_produced();
                    let end = (offset + chunk_size).min(sorted_focus.len());
                    let chunk = &sorted_focus[offset..end];
                    let next_table = Arc::new(self.build_this_table(&ctx, v_this, chunk)?);
                    node.replace_input_table(next_table);
                    match cursor::collect_table(&ctx, &node) {
                        Ok((table, _)) => {
                            self.select_results_batch(
                                si,
                                &table,
                                &ctx,
                                this_projected,
                                messages,
                                source_constraint,
                                &component,
                                params,
                                out,
                            )?;
                        }
                        Err(e) if is_recoverable_core_budget(&e) => {
                            // Break out so `node` and `ctx` drop and release all parent-memory
                            // reservations before scalar retries run on the remaining focuses.
                            fallback_from = Some(offset);
                            break;
                        }
                        Err(e) => return Err(e.into()),
                    }
                    if out.stop() {
                        return Ok(true);
                    }
                    offset = end;
                }
            }
            if let Some(start) = fallback_from {
                self.run_select_scalar_chunk(
                    si,
                    q,
                    &sorted_focus[start..],
                    messages,
                    source_constraint,
                    &component,
                    params,
                    out,
                )?;
            }
            Ok(true)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn run_select_scalar_chunk(
        &self,
        si: ShapeId,
        q: &Query,
        chunk: &[Id],
        messages: &[Literal],
        source_constraint: Option<&Term>,
        component: &NamedNode,
        params: &[(String, Term)],
        out: &mut Out,
    ) -> Result<()> {
        for (i, &focus) in chunk.iter().enumerate() {
            if i.is_multiple_of(256) {
                self.check_limits()?;
            }
            let mut binds = self.base_bindings(si, focus)?;
            for (n, t) in params {
                binds.push((n.as_str(), t.clone()));
            }
            let (table, ctx) = self.run_query(q, &binds)?;
            self.select_results(
                si,
                &table,
                &ctx,
                focus,
                messages,
                source_constraint.cloned(),
                component.clone(),
                params,
                out,
            )?;
            if out.stop() {
                return Ok(());
            }
        }
        Ok(())
    }

    fn build_this_table(
        &self,
        ctx: &Ctx,
        v_this: sparkles_core::sparql::table::VarId,
        sorted_chunk: &[Id],
    ) -> Result<Table> {
        let (table, _) = self.build_this_table_with_map(ctx, v_this, sorted_chunk)?;
        Ok(table)
    }

    fn build_this_table_with_map(
        &self,
        ctx: &Ctx,
        v_this: sparkles_core::sparql::table::VarId,
        sorted_chunk: &[Id],
    ) -> Result<(Table, Option<LocalFocusMap>)> {
        let mut col = Vec::with_capacity(sorted_chunk.len());
        let mut local_map: Option<LocalFocusMap> = None;
        for (i, &id) in sorted_chunk.iter().enumerate() {
            if i.is_multiple_of(1024) {
                self.check_limits()?;
            }
            if id.tag() == Tag::Local {
                let cid = self.to_ctx_id(ctx, id)?;
                local_map
                    .get_or_insert_with(LocalFocusMap::default)
                    .insert(cid, id);
                col.push(cid);
            } else {
                col.push(id);
            }
        }
        if local_map.is_some() {
            col.sort_unstable();
            col.dedup();
        }
        let len = col.len();
        Ok((
            Table {
                vars: vec![v_this],
                cols: vec![col],
                len,
                sorted: vec![v_this],
            },
            local_map,
        ))
    }

    /// Evaluate a focus-separable SHACL-AF CONSTRUCT rule in bounded sorted-`Id` chunks
    /// over `sorted_focus`, compiling the query once and reusing the plan across chunks.
    pub(crate) fn run_construct_batch(
        &self,
        q: &Query,
        sorted_focus: &[Id],
        mut on_chunk: impl FnMut(&Table, &Ctx, Option<&LocalFocusMap>) -> Result<()>,
    ) -> Result<ConstructBatchOutcome> {
        if sorted_focus.len() < 2 {
            return Ok(ConstructBatchOutcome::FallbackFrom(0));
        }
        let Some(chunk_size) = self.sparql_batch_chunk() else {
            return Ok(ConstructBatchOutcome::FallbackFrom(0));
        };
        let Some(pattern) = prepare_batched_construct(q) else {
            return Ok(ConstructBatchOutcome::FallbackFrom(0));
        };
        let depth = depth::check_query(q)?;
        depth::with_stack(depth, || {
            let ctx = self.build_query_ctx()?;
            let v_this = ctx.var("this");
            let first_end = chunk_size.min(sorted_focus.len());
            let first_chunk = &sorted_focus[..first_end];
            let (table0, local_map0) = self.build_this_table_with_map(&ctx, v_this, first_chunk)?;
            let mut node = {
                let mut planner = Planner::new(&ctx);
                match planner.plan_with_input_table(
                    &pattern,
                    &ActiveGraph::Default,
                    Arc::new(table0),
                ) {
                    Ok(n) => n,
                    Err(e) if is_recoverable_core_budget(&e) => {
                        return Ok(ConstructBatchOutcome::FallbackFrom(0));
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            #[cfg(test)]
            EMBEDDED_PLANS.with(|plans| plans.set(plans.get() + 1));
            let ctx = ctx.into_shared();

            self.check_limits()?;
            let table = match cursor::collect_table(&ctx, &node) {
                Ok((table, _)) => table,
                Err(e) if is_recoverable_core_budget(&e) => {
                    return Ok(ConstructBatchOutcome::FallbackFrom(0));
                }
                Err(e) => return Err(e.into()),
            };
            on_chunk(&table, &ctx, local_map0.as_ref())?;
            drop(table);

            let mut offset = first_end;
            while offset < sorted_focus.len() {
                self.check_limits()?;
                ctx.reset_rows_produced();
                let end = (offset + chunk_size).min(sorted_focus.len());
                let chunk = &sorted_focus[offset..end];
                let (next_table, next_local_map) =
                    self.build_this_table_with_map(&ctx, v_this, chunk)?;
                node.replace_input_table(Arc::new(next_table));
                match cursor::collect_table(&ctx, &node) {
                    Ok((table, _)) => {
                        on_chunk(&table, &ctx, next_local_map.as_ref())?;
                    }
                    Err(e) if is_recoverable_core_budget(&e) => {
                        return Ok(ConstructBatchOutcome::FallbackFrom(offset));
                    }
                    Err(e) => return Err(e.into()),
                }
                offset = end;
            }
            Ok(ConstructBatchOutcome::Completed)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn select_results_batch(
        &self,
        si: ShapeId,
        table: &Table,
        ctx: &Ctx,
        this_projected: bool,
        messages: &[Literal],
        source_constraint: Option<&Term>,
        component: &NamedNode,
        params: &[(String, Term)],
        out: &mut Out,
    ) -> Result<()> {
        if table.is_empty() {
            return Ok(());
        }
        let shape = &self.shapes.shapes[si];
        let col = |name: &str| table.col_of(ctx.var(name));
        let (c_value, c_path, c_msg, c_fail, c_this) = (
            col("value"),
            col("path"),
            col("message"),
            col("failure"),
            col("this"),
        );
        let c_this = c_this.ok_or_else(|| {
            anyhow!(
                "batched SHACL-SPARQL result missing $this column for shape {}",
                shape.node
            )
        })?;
        for row in 0..table.len() {
            if row.is_multiple_of(256) {
                self.check_limits()?;
            }
            let get = |c: Option<usize>| -> Result<Option<Term>> {
                match c {
                    Some(c) => Self::result_term(ctx, table.get(row, c)),
                    None => Ok(None),
                }
            };
            if let Some(Term::Literal(l)) = get(c_fail)?
                && l.value() == "true"
            {
                bail!(
                    "SHACL-SPARQL constraint of shape {} reported a failure",
                    shape.node
                );
            }
            let focus_term = Self::result_term(ctx, table.get(row, c_this))?.ok_or_else(|| {
                anyhow!(
                    "batched SHACL-SPARQL result had unbound $this for shape {}",
                    shape.node
                )
            })?;
            let value = get(c_value)?.or_else(|| shape.path.is_none().then(|| focus_term.clone()));
            let path = if shape.path.is_some() {
                RPath::Shape
            } else {
                match get(c_path)? {
                    Some(Term::NamedNode(p)) => RPath::Path(PropertyPath::Predicate(p)),
                    _ => RPath::None,
                }
            };
            let msgs = match get(c_msg)? {
                Some(Term::Literal(l)) => vec![l],
                _ => try_fill_template(messages, &|v| {
                    if let Some((_, t)) = params.iter().find(|(n, _)| n == v) {
                        return Ok(Some(display(t)));
                    }
                    if v == "this" && !this_projected {
                        return Ok(None);
                    }
                    let Some(c) = table.col_of(ctx.var(v)) else {
                        return Ok(None);
                    };
                    Ok(Self::result_term(ctx, table.get(row, c))?.map(|t| display(&t)))
                })?,
            };
            let default_focus = focus_term.clone();
            self.push(
                out,
                si,
                focus_term,
                path,
                value,
                component.clone(),
                source_constraint.cloned(),
                msgs,
                || format!("SPARQL SELECT constraint for {default_focus} returns a result"),
            )?;
            if out.stop() {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Start a bounded streaming session for evaluating an ASK `sh:ConstraintComponent` in
    /// sorted chunks, compiling the query once on the first chunk. Returns `Ok(None)` when
    /// the query or budget requires per-focus fallback.
    pub(crate) fn begin_ask_batch<'c>(
        &self,
        si: ShapeId,
        cc: &'c ComponentConstraint,
    ) -> Result<Option<AskBatchSession<'c>>> {
        debug_assert!(cc.ask);
        let Some(chunk_size) = self.sparql_batch_chunk() else {
            return Ok(None);
        };
        let Some((batched_pat, uses_this)) = prepare_batched_ask(&cc.parsed) else {
            return Ok(None);
        };
        let depth = depth::check_query(&cc.parsed)?;
        let ctx = self.build_query_ctx()?;
        let v_this = ctx.var("this");
        let v_value = ctx.var("value");
        Ok(Some(AskBatchSession {
            si,
            cc,
            batched_pat,
            uses_this,
            chunk_size,
            depth,
            v_this,
            v_value,
            ctx_slot: Some(ctx),
            compiled: None,
            scalar_only: false,
        }))
    }
}

/// Streaming session for batched ASK `sh:ConstraintComponent` validation.
/// Compiles the validator query once on the first chunk and reuses the plan across
/// subsequent bounded chunks of `(focus, value)` pairs.
pub(crate) struct AskBatchSession<'c> {
    si: ShapeId,
    cc: &'c ComponentConstraint,
    batched_pat: GraphPattern,
    uses_this: bool,
    pub(crate) chunk_size: usize,
    depth: usize,
    v_this: sparkles_core::sparql::table::VarId,
    v_value: sparkles_core::sparql::table::VarId,
    ctx_slot: Option<Ctx>,
    compiled: Option<(sparkles_core::sparql::plan::Node, Arc<Ctx>)>,
    scalar_only: bool,
}

fn is_recoverable_core_budget(err: &sparkles_core::Error) -> bool {
    matches!(
        err,
        sparkles_core::Error::BudgetExceeded(b)
            if matches!(
                b.kind,
                sparkles_core::BudgetKind::Rows
                    | sparkles_core::BudgetKind::Memory
                    | sparkles_core::BudgetKind::ServerMemory
            )
    )
}

impl AskBatchSession<'_> {
    fn release_batch_state(&mut self) {
        self.compiled = None;
        self.ctx_slot = None;
        self.scalar_only = true;
    }

    pub(crate) fn run_chunk(
        &mut self,
        engine: &Engine<'_>,
        pairs: &[(Id, Id)],
        out: &mut Out,
    ) -> Result<()> {
        if pairs.is_empty() || out.stop() {
            return Ok(());
        }
        depth::with_stack(self.depth, || self.run_chunk_on(engine, pairs, out))
    }

    fn run_chunk_on(
        &mut self,
        engine: &Engine<'_>,
        pairs: &[(Id, Id)],
        out: &mut Out,
    ) -> Result<()> {
        let shape = &engine.shapes.shapes[self.si];
        let comp = &self.cc.component.iri;
        let param = |v: &str| {
            self.cc
                .bindings
                .iter()
                .find(|(n, _)| n == v)
                .map(|(_, t)| display(t))
        };

        if self.scalar_only {
            return self.run_scalar_chunk(engine, shape, comp, &param, pairs, out);
        }

        let mut offset = 0usize;
        while offset < pairs.len() {
            engine.check_limits()?;
            let end = (offset + self.chunk_size).min(pairs.len());
            let chunk = &pairs[offset..end];
            if self.uses_this {
                let mut mapped: Vec<(Id, Id)> = Vec::with_capacity(chunk.len());
                for (i, &(f, v)) in chunk.iter().enumerate() {
                    if i.is_multiple_of(1024) {
                        engine.check_limits()?;
                    }
                    let active_ctx = self
                        .compiled
                        .as_ref()
                        .map(|(_, c)| c.as_ref())
                        .unwrap_or_else(|| self.ctx_slot.as_ref().expect("ctx available"));
                    mapped.push((
                        engine.to_ctx_id(active_ctx, f)?,
                        engine.to_ctx_id(active_ctx, v)?,
                    ));
                }
                let mut uniq = mapped.clone();
                uniq.sort_unstable();
                uniq.dedup();
                let mut col_this = Vec::with_capacity(uniq.len());
                let mut col_val = Vec::with_capacity(uniq.len());
                for &(f_id, v_id) in &uniq {
                    col_this.push(f_id);
                    col_val.push(v_id);
                }
                let input_table = Arc::new(Table {
                    vars: vec![self.v_this, self.v_value],
                    cols: vec![col_this, col_val],
                    len: uniq.len(),
                    sorted: vec![self.v_this, self.v_value],
                });
                let res = match self.exec_batch(engine, input_table) {
                    Ok(t) => t,
                    Err(e) if is_recoverable_core_budget(&e) => {
                        drop(mapped);
                        // Drop the batch context and compiled plan before running scalar
                        // retries so parent-memory reservations are released first and
                        // later chunks stay in scalar mode without re-entering a latched
                        // batch context.
                        self.release_batch_state();
                        return self.run_scalar_chunk(
                            engine,
                            shape,
                            comp,
                            &param,
                            &pairs[offset..],
                            out,
                        );
                    }
                    Err(e) => return Err(e.into()),
                };
                let c_this = res.col_of(self.v_this).ok_or_else(|| {
                    anyhow!("batched ASK missing $this column for shape {}", shape.node)
                })?;
                let c_val = res.col_of(self.v_value).ok_or_else(|| {
                    anyhow!("batched ASK missing $value column for shape {}", shape.node)
                })?;
                let mut passed: Vec<(Id, Id)> = Vec::with_capacity(res.len());
                for row in 0..res.len() {
                    passed.push((res.get(row, c_this), res.get(row, c_val)));
                }
                passed.sort_unstable();
                for (idx, (&(orig_f, orig_v), &(cf, cv))) in chunk.iter().zip(&mapped).enumerate() {
                    if idx.is_multiple_of(256) {
                        engine.check_limits()?;
                    }
                    if passed.binary_search(&(cf, cv)).is_err() {
                        self.report_ask_violation(
                            engine, shape, comp, &param, orig_f, orig_v, out,
                        )?;
                        if out.stop() {
                            return Ok(());
                        }
                    }
                }
            } else {
                let mut mapped_vals: Vec<Id> = Vec::with_capacity(chunk.len());
                for (i, &(_, v)) in chunk.iter().enumerate() {
                    if i.is_multiple_of(1024) {
                        engine.check_limits()?;
                    }
                    let active_ctx = self
                        .compiled
                        .as_ref()
                        .map(|(_, c)| c.as_ref())
                        .unwrap_or_else(|| self.ctx_slot.as_ref().expect("ctx available"));
                    mapped_vals.push(engine.to_ctx_id(active_ctx, v)?);
                }
                let mut uniq_vals = mapped_vals.clone();
                uniq_vals.sort_unstable();
                uniq_vals.dedup();
                let len = uniq_vals.len();
                let input_table = Arc::new(Table {
                    vars: vec![self.v_value],
                    cols: vec![uniq_vals],
                    len,
                    sorted: vec![self.v_value],
                });
                let res = match self.exec_batch(engine, input_table) {
                    Ok(t) => t,
                    Err(e) if is_recoverable_core_budget(&e) => {
                        drop(mapped_vals);
                        self.release_batch_state();
                        return self.run_scalar_chunk(
                            engine,
                            shape,
                            comp,
                            &param,
                            &pairs[offset..],
                            out,
                        );
                    }
                    Err(e) => return Err(e.into()),
                };
                let c_val = res.col_of(self.v_value).ok_or_else(|| {
                    anyhow!("batched ASK missing $value column for shape {}", shape.node)
                })?;
                let mut passed: Vec<Id> = res.cols[c_val].clone();
                passed.sort_unstable();
                for (idx, (&(orig_f, orig_v), &cv)) in chunk.iter().zip(&mapped_vals).enumerate() {
                    if idx.is_multiple_of(256) {
                        engine.check_limits()?;
                    }
                    if passed.binary_search(&cv).is_err() {
                        self.report_ask_violation(
                            engine, shape, comp, &param, orig_f, orig_v, out,
                        )?;
                        if out.stop() {
                            return Ok(());
                        }
                    }
                }
            }
            offset = end;
        }
        Ok(())
    }

    fn exec_batch(
        &mut self,
        engine: &Engine<'_>,
        input_table: Arc<Table>,
    ) -> sparkles_core::Result<RetainedTable> {
        if let Some((node, shared_ctx)) = &mut self.compiled {
            shared_ctx.reset_rows_produced();
            node.replace_input_table(input_table);
            let (res, _) = cursor::collect_table(shared_ctx, node)?;
            Ok(res)
        } else {
            let ctx_ref = self.ctx_slot.as_ref().expect("ctx available");
            let node = {
                let mut planner = Planner::new(ctx_ref);
                engine.bind_shape_constants(self.si, ctx_ref, &mut planner, &self.cc.bindings);
                planner.plan_with_input_table(
                    &self.batched_pat,
                    &ActiveGraph::Default,
                    input_table,
                )?
            };
            #[cfg(test)]
            EMBEDDED_PLANS.with(|plans| plans.set(plans.get() + 1));
            let shared_ctx = self.ctx_slot.take().expect("ctx available").into_shared();
            self.compiled = Some((node, shared_ctx));
            let (node, shared_ctx) = self.compiled.as_mut().expect("compiled");
            let (res, _) = cursor::collect_table(shared_ctx, node)?;
            Ok(res)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_scalar_chunk(
        &self,
        engine: &Engine<'_>,
        shape: &crate::shapes::Shape,
        comp: &NamedNode,
        param: &dyn Fn(&str) -> Option<String>,
        chunk: &[(Id, Id)],
        out: &mut Out,
    ) -> Result<()> {
        for (i, &(focus, value)) in chunk.iter().enumerate() {
            if i.is_multiple_of(256) {
                engine.check_limits()?;
            }
            let mut binds = engine.base_bindings(self.si, focus)?;
            for (n, t) in &self.cc.bindings {
                binds.push((n.as_str(), t.clone()));
            }
            let vt = engine.term(value)?;
            binds.push(("value", vt));
            let (table, _) = engine.run_query(&self.cc.parsed, &binds)?;
            if table.is_empty() {
                self.report_ask_violation(engine, shape, comp, param, focus, value, out)?;
                if out.stop() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn report_ask_violation(
        &self,
        engine: &Engine<'_>,
        shape: &crate::shapes::Shape,
        comp: &NamedNode,
        param: &dyn Fn(&str) -> Option<String>,
        focus: Id,
        value: Id,
        out: &mut Out,
    ) -> Result<()> {
        let vt = engine.term(value)?;
        let msgs = fill_template(&self.cc.messages, &|name| {
            if name == "value" {
                return Some(display(&vt));
            }
            param(name)
        });
        let path = if shape.path.is_some() {
            RPath::Shape
        } else {
            RPath::None
        };
        engine.push(
            out,
            self.si,
            engine.term(focus)?,
            path,
            Some(vt.clone()),
            comp.clone(),
            None,
            msgs,
            || format!("SPARQL ASK constraint for {vt} returns false"),
        )
    }
}

/// `t` with the blank nodes of a query's result renamed ([`Engine::fresh_result_term`]).
fn fresh_blank_nodes(ctx: &Ctx, t: Term, tag: &str) -> Term {
    match t {
        Term::BlankNode(b) if sparkles_core::store::parse_bnode_label(b.as_str()).is_none() => {
            let label = ctx
                .outside_label(b.as_str())
                .unwrap_or_else(|| format!("{tag}x{}", b.as_str()));
            Term::BlankNode(oxrdf::BlankNode::new_unchecked(label))
        }
        Term::Triple(tr) => {
            let tr = *tr;
            let subject = match fresh_blank_nodes(ctx, tr.subject.into(), tag) {
                Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                _ => unreachable!("a subject stays a subject"),
            };
            let object = fresh_blank_nodes(ctx, tr.object, tag);
            Term::Triple(Box::new(oxrdf::Triple::new(subject, tr.predicate, object)))
        }
        t => t,
    }
}

#[cfg(test)]
#[path = "sparql_tests.rs"]
mod tests;
