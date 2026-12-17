//! Shared error, option and lossy-axiom reporting types for OWL ontology syntax writers.

use crate::MAX_NESTING;
use crate::model::{Annotation, Axiom, AxiomKind, ClassExpression, DataRange, Header};
use std::fmt;

/// The maximum number of skipped-axiom entries retained in a [`WriteReport`], keeping
/// memory bounded even on large ontologies written to a lossy target syntax.
pub const MAX_REPORTED_SKIPPED: usize = 1_000;

/// Options shared by ontology syntax writers that may encounter axioms a target syntax
/// cannot represent cleanly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteOptions {
    /// When `true`, refuse the first axiom or construct the target syntax cannot
    /// represent cleanly instead of skipping it and recording it in [`WriteReport`].
    pub strict: bool,
}

/// An axiom that a target syntax could not represent cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedAxiom {
    pub axiom: Axiom,
    pub reason: String,
}

/// Outcome of writing an ontology document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteReport {
    /// Number of axioms written (or translated into the target syntax).
    pub written_axioms: usize,
    /// Total number of axioms skipped because the target syntax cannot represent them.
    pub skipped_count: usize,
    /// Bounded sample (up to [`MAX_REPORTED_SKIPPED`]) of skipped axioms and reasons.
    pub skipped: Vec<SkippedAxiom>,
    /// Total number of ontology header annotations skipped because the target syntax
    /// cannot represent them.
    pub skipped_header_count: usize,
    /// Bounded sample (up to [`MAX_REPORTED_SKIPPED`]) of skipped header annotation
    /// diagnostics.
    pub skipped_header: Vec<String>,
}

impl WriteReport {
    /// Record an axiom that could not be represented cleanly.
    pub fn record_skipped(&mut self, axiom: &Axiom, reason: impl Into<String>) {
        self.skipped_count += 1;
        if self.skipped.len() < MAX_REPORTED_SKIPPED && !axiom_exceeds_nesting(axiom) {
            self.skipped.push(SkippedAxiom {
                axiom: axiom.clone(),
                reason: reason.into(),
            });
        }
    }

    /// Record an ontology header annotation that could not be represented cleanly.
    pub fn record_skipped_header(&mut self, reason: impl Into<String>) {
        self.skipped_header_count += 1;
        if self.skipped_header.len() < MAX_REPORTED_SKIPPED {
            self.skipped_header.push(reason.into());
        }
    }

    /// Whether every axiom and header annotation was written without loss.
    pub fn is_lossless(&self) -> bool {
        self.skipped_count == 0 && self.skipped_header_count == 0
    }

    #[doc(hidden)]
    pub fn skip_or_err(
        &mut self,
        options: WriteOptions,
        renderer: &crate::ofn::Renderer,
        ax: &Axiom,
        reason: &str,
    ) -> Result<(), WriteError> {
        if options.strict {
            let rendered = if axiom_exceeds_nesting(ax) {
                format!(
                    "{} (exceeds max nesting depth {MAX_NESTING})",
                    ax.axiom_type().name()
                )
            } else {
                renderer.axiom(ax)
            };
            return Err(WriteError::Unsupported(format!("{reason}: {rendered}")));
        }
        self.record_skipped(ax, reason);
        Ok(())
    }

    #[doc(hidden)]
    pub fn skip_header_or_err(
        &mut self,
        options: WriteOptions,
        renderer: &crate::ofn::Renderer,
        ann: &Annotation,
        reason: &str,
    ) -> Result<(), WriteError> {
        let rendered = if max_ann_depth(ann, 1) > MAX_NESTING {
            format!(
                "Annotation({} … exceeds max nesting depth {MAX_NESTING})",
                ann.property.as_str()
            )
        } else {
            renderer.annotation(ann)
        };
        if options.strict {
            return Err(WriteError::Unsupported(format!("{reason}: {rendered}")));
        }
        self.record_skipped_header(format!("{reason}: {rendered}"));
        Ok(())
    }
}

// Writers count model nodes, including named leaves. RDF profile checks count
// the blank-node expressions entered by the reader. Stop descending at the
// first unsupported level, even for programmatically constructed axioms.
struct Nesting<F> {
    named_leaves: bool,
    step: F,
}

impl<E, F: FnMut() -> Result<(), E>> Nesting<F> {
    fn class(&mut self, c: &ClassExpression, d: usize) -> Result<usize, E> {
        use ClassExpression as C;
        (self.step)()?;
        if !self.named_leaves && matches!(c, C::Class(_)) {
            return Ok(d.saturating_sub(1));
        }
        if d > MAX_NESTING {
            return Ok(d);
        }
        match c {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                let mut depth = d;
                for child in cs {
                    depth = depth.max(self.class(child, d + 1)?);
                }
                Ok(depth)
            }
            C::ObjectComplementOf(x)
            | C::ObjectSomeValuesFrom(_, x)
            | C::ObjectAllValuesFrom(_, x)
            | C::ObjectMinCardinality(_, _, Some(x))
            | C::ObjectMaxCardinality(_, _, Some(x))
            | C::ObjectExactCardinality(_, _, Some(x)) => self.class(x, d + 1),
            C::DataSomeValuesFrom(_, r)
            | C::DataAllValuesFrom(_, r)
            | C::DataMinCardinality(_, _, Some(r))
            | C::DataMaxCardinality(_, _, Some(r))
            | C::DataExactCardinality(_, _, Some(r)) => self.range(r, d + 1),
            C::Class(_)
            | C::ObjectOneOf(_)
            | C::ObjectHasValue(..)
            | C::ObjectHasSelf(_)
            | C::DataHasValue(..)
            | C::ObjectMinCardinality(_, _, None)
            | C::ObjectMaxCardinality(_, _, None)
            | C::ObjectExactCardinality(_, _, None)
            | C::DataMinCardinality(_, _, None)
            | C::DataMaxCardinality(_, _, None)
            | C::DataExactCardinality(_, _, None) => Ok(d),
        }
    }

    fn range(&mut self, r: &DataRange, d: usize) -> Result<usize, E> {
        (self.step)()?;
        if !self.named_leaves && matches!(r, DataRange::Datatype(_)) {
            return Ok(d.saturating_sub(1));
        }
        if d > MAX_NESTING {
            return Ok(d);
        }
        match r {
            DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
                let mut depth = d;
                for child in rs {
                    depth = depth.max(self.range(child, d + 1)?);
                }
                Ok(depth)
            }
            DataRange::ComplementOf(x) => self.range(x, d + 1),
            DataRange::Datatype(_) | DataRange::OneOf(_) | DataRange::DatatypeRestriction(..) => {
                Ok(d)
            }
        }
    }

    fn annotation(&mut self, a: &Annotation, d: usize) -> Result<usize, E> {
        (self.step)()?;
        let mut depth = d;
        if d <= MAX_NESTING {
            for child in &a.annotations {
                depth = depth.max(self.annotation(child, d + 1)?);
            }
        }
        Ok(depth)
    }

    fn exceeds(&mut self, ax: &Axiom) -> Result<bool, E> {
        use crate::model::SwrlAtom;
        use AxiomKind as K;
        for a in &ax.annotations {
            if self.annotation(a, 1)? > MAX_NESTING {
                return Ok(true);
            }
        }
        let depth = match &ax.kind {
            K::SubClassOf(a, b) => self.class(a, 1)?.max(self.class(b, 1)?),
            K::EquivalentClasses(cs) => {
                for c in cs {
                    if self.class(c, 1)? > MAX_NESTING {
                        return Ok(true);
                    }
                }
                0
            }
            K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
                for c in cs {
                    if self.class(c, 1)? > MAX_NESTING {
                        return Ok(true);
                    }
                }
                0
            }
            K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::HasKey(c, _, _)
            | K::ClassAssertion(c, _) => self.class(c, 1)?,
            K::DataPropertyRange(_, r) | K::DatatypeDefinition(_, r) => self.range(r, 1)?,
            K::DlSafeRule(rule) => {
                for atom in rule.body.iter().chain(&rule.head) {
                    (self.step)()?;
                    let depth = match atom {
                        SwrlAtom::ClassAtom(c, _) => self.class(c, 1)?,
                        SwrlAtom::DataRangeAtom(r, _) => self.range(r, 1)?,
                        _ => continue,
                    };
                    if depth > MAX_NESTING {
                        return Ok(true);
                    }
                }
                0
            }
            _ => 0,
        };
        Ok(depth > MAX_NESTING)
    }
}

fn writer_nesting() -> Nesting<impl FnMut() -> Result<(), std::convert::Infallible>> {
    Nesting {
        named_leaves: true,
        step: || Ok(()),
    }
}

#[doc(hidden)]
pub fn max_ce_depth(c: &ClassExpression, d: usize) -> usize {
    writer_nesting().class(c, d).unwrap()
}

#[doc(hidden)]
pub fn max_dr_depth(r: &DataRange, d: usize) -> usize {
    writer_nesting().range(r, d).unwrap()
}

#[doc(hidden)]
pub fn max_ann_depth(a: &Annotation, d: usize) -> usize {
    writer_nesting().annotation(a, d).unwrap()
}

#[doc(hidden)]
pub fn axiom_exceeds_nesting(ax: &Axiom) -> bool {
    writer_nesting().exceeds(ax).unwrap()
}

#[doc(hidden)]
pub fn exceeds_reader_nesting<E>(
    ax: &Axiom,
    step: impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    Nesting {
        named_leaves: false,
        step,
    }
    .exceeds(ax)
}

#[doc(hidden)]
pub fn check_header_depth(header: &Header, syntax: &str) -> Result<(), WriteError> {
    for a in &header.annotations {
        if max_ann_depth(a, 1) > MAX_NESTING {
            return Err(WriteError::Unsupported(format!(
                "{syntax} header annotation nests deeper than {MAX_NESTING} levels"
            )));
        }
    }
    Ok(())
}

#[doc(hidden)]
pub fn check_axiom_depth(ax: &Axiom, syntax: &str) -> Result<(), WriteError> {
    for a in &ax.annotations {
        if max_ann_depth(a, 1) > MAX_NESTING {
            return Err(WriteError::Unsupported(format!(
                "{syntax} annotation nests deeper than {MAX_NESTING} levels"
            )));
        }
    }
    if axiom_exceeds_nesting(ax) {
        return Err(WriteError::Unsupported(format!(
            "{syntax} expression nests deeper than {MAX_NESTING} levels"
        )));
    }
    Ok(())
}

/// W3C SPARQL 1.1 / OWL 2 `PN_CHARS_BASE` production.
#[doc(hidden)]
pub fn is_pn_chars_base(c: char) -> bool {
    matches!(
        c as u32,
        0x41..=0x5A
            | 0x61..=0x7A
            | 0xC0..=0xD6
            | 0xD8..=0xF6
            | 0xF8..=0x2FF
            | 0x370..=0x37D
            | 0x37F..=0x1FFF
            | 0x200C..=0x200D
            | 0x2070..=0x218F
            | 0x2C00..=0x2FEF
            | 0x3001..=0xD7FF
            | 0xF900..=0xFDCF
            | 0xFDF0..=0xFFFD
            | 0x10000..=0xEFFFF
    )
}

/// W3C SPARQL 1.1 / OWL 2 `PN_CHARS_U` (`PN_CHARS_BASE | '_'`).
#[doc(hidden)]
pub fn is_pn_chars_u(c: char) -> bool {
    is_pn_chars_base(c) || c == '_'
}

/// W3C SPARQL 1.1 / OWL 2 `PN_CHARS`.
#[doc(hidden)]
pub fn is_pn_chars(c: char) -> bool {
    is_pn_chars_u(c)
        || matches!(
            c as u32,
            0x2D | 0x30..=0x39 | 0xB7 | 0x0300..=0x036F | 0x203F..=0x2040
        )
}

/// W3C SPARQL 1.1 / OWL 2 `PN_PREFIX`: `PN_CHARS_BASE ((PN_CHARS | '.')* PN_CHARS)?`.
#[doc(hidden)]
pub fn is_pn_prefix(s: &str) -> bool {
    let mut cs = s.chars();
    let Some(first) = cs.next() else {
        return false;
    };
    if !is_pn_chars_base(first) {
        return false;
    }
    let mut last = first;
    for c in cs {
        if !(is_pn_chars(c) || c == '.') {
            return false;
        }
        last = c;
    }
    last != '.'
}

/// W3C simplified `PN_LOCAL`: `(PN_CHARS_U | [0-9]) ((PN_CHARS | '.')* PN_CHARS)?`.
#[doc(hidden)]
pub fn is_pn_local(s: &str) -> bool {
    let mut cs = s.chars();
    let Some(first) = cs.next() else {
        return false;
    };
    if !(is_pn_chars_u(first) || first.is_ascii_digit()) {
        return false;
    }
    let mut last = first;
    for c in cs {
        if !(is_pn_chars(c) || c == '.') {
            return false;
        }
        last = c;
    }
    last != '.'
}

/// W3C SPARQL 1.1 `BLANK_NODE_LABEL` body (the part after `_:`):
/// `(PN_CHARS_U | [0-9]) ((PN_CHARS | '.')* PN_CHARS)?`.
#[doc(hidden)]
pub fn is_blank_node_label(s: &str) -> bool {
    is_pn_local(s)
}

/// An error from an ontology syntax writer.
#[derive(Debug)]
pub enum WriteError {
    /// An underlying I/O error while streaming output.
    Io(std::io::Error),
    /// A construct or character the target syntax cannot represent (or a strict refusal).
    Unsupported(String),
}

impl From<std::io::Error> for WriteError {
    fn from(e: std::io::Error) -> Self {
        WriteError::Io(e)
    }
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Io(e) => write!(f, "{e}"),
            WriteError::Unsupported(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WriteError::Io(e) => Some(e),
            WriteError::Unsupported(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Class, Datatype, DlSafeRule, SwrlAtom, SwrlVariable};

    #[test]
    fn rule_body_and_head_obey_the_writer_depth_limit() {
        let mut class = ClassExpression::Class(Class::new("urn:C"));
        let mut range = DataRange::Datatype(Datatype::new("urn:d"));
        for _ in 0..MAX_NESTING {
            class = ClassExpression::not(class);
            range = DataRange::ComplementOf(Box::new(range));
        }
        let var = SwrlVariable::new("urn:v");
        for (body, head) in [
            (vec![SwrlAtom::ClassAtom(class, var.clone().into())], vec![]),
            (vec![], vec![SwrlAtom::DataRangeAtom(range, var.into())]),
        ] {
            let ax = Axiom::new(AxiomKind::DlSafeRule(DlSafeRule::new(body, head)));
            assert!(!exceeds_reader_nesting(&ax, || Ok::<_, ()>(())).unwrap());
            assert!(axiom_exceeds_nesting(&ax));
            assert!(check_axiom_depth(&ax, "test").is_err());
        }
    }
}
