//! Data values of literals under the OWL 2 datatype map (roadmap item 518).
//!
//! The OWL 2 RL/RDF rules `dt-type2`, `dt-eq` and `dt-diff` speak of every literal: each
//! literal has the types whose value spaces hold its value, two literals with the same
//! value are `owl:sameAs`, and two with different values are `owl:differentFrom`. As
//! rules they would type every literal and relate every pair of literals. This module
//! decides them for one literal or one pair instead, from the literal's term alone, so
//! that the reasoner reads them where a rule or a check needs them.
//!
//! [`canonical`] maps a literal to one literal per data value, so that two literals have
//! the same value exactly when their canonical literals are the same term. The rules of
//! `owl-rl` that compare values (keys, inverse functional properties and
//! `owl:hasValue`) state each literal value of their properties in canonical form
//! through the `canonicalValue` builtin, which is `dt-eq` followed by `eq-rep-o`, and so
//! join values where they joined terms. [`same_value`] gives `dt-eq` and `dt-diff` for a
//! pair, which the diagnostics use to report two different values of a functional
//! property, of a property limited to one value, or of one `owl:sameAs` class
//! (`eq-diff1`). [`has_type`] gives `dt-type2`, which `isDType` and the datatype check
//! read.
//!
//! Equality is the identity of data values that OWL 2 defines (OWL 2 Structural
//! Specification §4). The value spaces of `owl:real` (holding `xsd:decimal` and the
//! integer types), `xsd:double` and `xsd:float` are pairwise disjoint, so `"1"^^xsd:integer`
//! and `"1.0"^^xsd:decimal` are one value and `"1"^^xsd:integer` and `"1.0E0"^^xsd:double`
//! are two. Floating-point values are equal when they are the same value, so `-0` and `+0`
//! are two values and every `NaN` is one. Strings, `rdf:PlainLiteral` without a language
//! tag and the string types derived from `xsd:string` share one value space, a language
//! tag compares without case, and date-times with a timezone are equal when they name the
//! same instant. Literals outside the datatype map, such as `xsd:date` or a datatype
//! outside the XSD namespace, `rdf:XMLLiteral` and literals that are ill-typed for their
//! own datatype have no value here, and no conclusion is drawn about them.

use crate::diagnostics::{Exact, STRING_TYPES, XSD, has_timezone, string_in, well_typed_other};
use oxrdf::vocab::xsd;
use oxrdf::{Literal, NamedNode};
use sparkles_core::sparql::value::Value;

const RDF_PLAIN_LITERAL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#PlainLiteral";

/// The canonical literal of `lit`'s data value, or `None` when `lit` has no value in the
/// OWL 2 datatype map that this module implements. Two literals have the same value
/// exactly when their canonical literals are equal.
///
/// The canonical literal of a number of `owl:real` is an `xsd:integer` when the number is
/// integral and an `xsd:decimal` otherwise, each in its XSD canonical lexical form. That of
/// a string is the simple literal, with a lowercase language tag when it has one, that of
/// an `xsd:dateTime` with a timezone is the same instant in UTC, and the others keep their
/// datatype with a canonical lexical form.
pub fn canonical(lit: &Literal) -> Option<Literal> {
    let lex = lit.value();
    if let Some(lang) = lit.language() {
        // a base direction (RDF 1.2) is outside the OWL 2 datatype map
        if lit.direction().is_some() {
            return None;
        }
        return Some(Literal::new_language_tagged_literal_unchecked(
            lex,
            lang.to_ascii_lowercase(),
        ));
    }
    let dt = lit.datatype();
    let dt = dt.as_str();
    if dt == RDF_PLAIN_LITERAL {
        let (text, lang) = lex.rsplit_once('@')?;
        if lang.is_empty() {
            return Some(Literal::new_simple_literal(text));
        }
        if !string_in(lang, "language") {
            return None;
        }
        return Some(Literal::new_language_tagged_literal_unchecked(
            text,
            lang.to_ascii_lowercase(),
        ));
    }
    let local = dt.strip_prefix(XSD)?;
    match local {
        "decimal" => real(lex.trim(), false),
        "double" => match Value::from_typed(lex.trim(), xsd::DOUBLE.as_str()) {
            Value::Double(d) => Some(Literal::new_typed_literal(d.to_string(), xsd::DOUBLE)),
            _ => None,
        },
        "float" => match Value::from_typed(lex.trim(), xsd::FLOAT.as_str()) {
            Value::Float(f) => Some(Literal::new_typed_literal(f.to_string(), xsd::FLOAT)),
            _ => None,
        },
        l if STRING_TYPES.contains(&l) => {
            string_in(lex, l).then(|| Literal::new_simple_literal(lex))
        }
        "boolean" => match lex.trim() {
            "true" | "1" => Some(Literal::from(true)),
            "false" | "0" => Some(Literal::from(false)),
            _ => None,
        },
        "dateTime" | "dateTimeStamp" => {
            let lex = lex.trim();
            if well_typed_other(lex, local) != Some(true) {
                return None;
            }
            let d: oxsdatatypes::DateTime = lex.parse().ok()?;
            let d = if has_timezone(lex) {
                d.adjust(Some(oxsdatatypes::TimezoneOffset::UTC))?
            } else {
                d
            };
            Some(Literal::new_typed_literal(d.to_string(), xsd::DATE_TIME))
        }
        "anyURI" => Some(Literal::new_typed_literal(
            lex.split_whitespace().collect::<Vec<_>>().join(" "),
            xsd::ANY_URI,
        )),
        "hexBinary" => {
            let lex = lex.trim();
            (well_typed_other(lex, local) == Some(true))
                .then(|| Literal::new_typed_literal(lex.to_ascii_uppercase(), xsd::HEX_BINARY))
        }
        "base64Binary" => {
            let lex: String = lex.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            (well_typed_other(&lex, local) == Some(true))
                .then(|| Literal::new_typed_literal(lex, xsd::BASE_64_BINARY))
        }
        l => {
            let exact = Exact::parse(lex.trim(), true)?;
            exact.in_integer_type(l).then_some(())?;
            real(lex.trim(), true)
        }
    }
}

/// The canonical literal of a number of `owl:real` read exactly from a decimal (or, with
/// `integer`, an integer) lexical form: an `xsd:integer` when it is integral and an
/// `xsd:decimal` otherwise.
fn real(lex: &str, integer: bool) -> Option<Literal> {
    Exact::parse(lex, integer)?;
    let (neg, body) = match lex.as_bytes().first() {
        Some(b'-') => (true, &lex[1..]),
        Some(b'+') => (false, &lex[1..]),
        _ => (false, lex),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    let zero = int.is_empty() && frac.is_empty();
    let sign = if neg && !zero { "-" } else { "" };
    let int = if int.is_empty() { "0" } else { int };
    Some(if frac.is_empty() {
        Literal::new_typed_literal(format!("{sign}{int}"), xsd::INTEGER)
    } else {
        Literal::new_typed_literal(format!("{sign}{int}.{frac}"), xsd::DECIMAL)
    })
}

/// `dt-eq` and `dt-diff` for a pair of literals: `Some(true)` when they have the same data
/// value, `Some(false)` when they have different ones, and `None` when either has no
/// value in the datatype map, which decides neither.
pub fn same_value(a: &Literal, b: &Literal) -> Option<bool> {
    if a == b {
        return canonical(a).map(|_| true);
    }
    Some(canonical(a)? == canonical(b)?)
}

/// `dt-type2` for a literal and a datatype of the OWL 2 RL datatype map: whether the
/// literal's value is in the value space of `datatype`, or `None` when this is not
/// decided. Unlike the datatype check, which treats `xsd:double` and `xsd:float` as one
/// family so that it never reports a value it cannot place, a value of one of them is
/// never in the other.
pub fn has_type(lit: &Literal, datatype: &NamedNode) -> Option<bool> {
    let float = |d: &str| d == xsd::DOUBLE.as_str() || d == xsd::FLOAT.as_str();
    let own = lit.datatype();
    if lit.language().is_none()
        && float(own.as_str())
        && float(datatype.as_str())
        && own.as_str() != datatype.as_str()
    {
        // well-typed or not, the value is not one of the other floating-point type
        return Some(false);
    }
    crate::diagnostics::in_value_space(lit, datatype.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(lex: &str, local: &str) -> Literal {
        Literal::new_typed_literal(lex, NamedNode::new_unchecked(format!("{XSD}{local}")))
    }

    fn same(a: &Literal, b: &Literal) -> Option<bool> {
        let r = same_value(a, b);
        assert_eq!(r, same_value(b, a), "{a} {b}");
        r
    }

    #[test]
    fn numbers_of_owl_real_compare_by_value() {
        let one = typed("1", "integer");
        for other in [
            typed("01", "integer"),
            typed("+1", "integer"),
            typed("1.0", "decimal"),
            typed("1.", "decimal"),
            typed("01.000", "decimal"),
            typed("1", "int"),
            typed("1", "unsignedByte"),
            typed(" 1 ", "long"),
        ] {
            assert_eq!(same(&one, &other), Some(true), "{other}");
            assert_eq!(canonical(&other), Some(one.clone()), "{other}");
        }
        assert_eq!(same(&one, &typed("2", "integer")), Some(false));
        assert_eq!(
            same(&typed("-0", "integer"), &typed("0.0", "decimal")),
            Some(true)
        );
        assert_eq!(
            same(&typed("1.50", "decimal"), &typed("1.5", "decimal")),
            Some(true)
        );
        assert_eq!(
            canonical(&typed("-.50", "decimal")),
            Some(typed("-0.5", "decimal"))
        );
        // exact beyond 128 bits
        let big = "123456789012345678901234567890123456789012345";
        assert_eq!(
            same(
                &typed(big, "integer"),
                &typed(&format!("+0{big}.000"), "decimal")
            ),
            Some(true)
        );
        assert_eq!(
            same(
                &typed(big, "integer"),
                &typed(&format!("{big}1"), "integer")
            ),
            Some(false)
        );
    }

    #[test]
    fn disjoint_value_spaces_hold_different_values() {
        let one = typed("1", "integer");
        assert_eq!(same(&one, &typed("1.0E0", "double")), Some(false));
        assert_eq!(same(&one, &typed("1", "float")), Some(false));
        assert_eq!(
            same(&typed("1", "double"), &typed("1", "float")),
            Some(false)
        );
        assert_eq!(same(&one, &Literal::new_simple_literal("1")), Some(false));
        assert_eq!(same(&one, &Literal::from(true)), Some(false));
        assert_eq!(
            same(&typed("0A", "hexBinary"), &typed("Cg==", "base64Binary")),
            Some(false)
        );
    }

    #[test]
    fn floating_point_values_are_identical_or_not() {
        assert_eq!(
            same(&typed("1.0E0", "double"), &typed("1", "double")),
            Some(true)
        );
        assert_eq!(
            same(&typed("100", "double"), &typed("1E2", "double")),
            Some(true)
        );
        assert_eq!(
            same(&typed("0", "double"), &typed("-0", "double")),
            Some(false)
        );
        assert_eq!(
            same(&typed("NaN", "double"), &typed("NaN", "double")),
            Some(true)
        );
        assert_eq!(
            same(&typed("INF", "float"), &typed("+INF", "float")),
            Some(true)
        );
        assert_eq!(
            same(&typed("0.1", "float"), &typed("0.10", "float")),
            Some(true)
        );
    }

    #[test]
    fn strings_share_one_value_space() {
        let abc = Literal::new_simple_literal("abc");
        assert_eq!(same(&abc, &typed("abc", "token")), Some(true));
        assert_eq!(same(&abc, &typed("abc", "NCName")), Some(true));
        assert_eq!(
            same(
                &abc,
                &Literal::new_typed_literal("abc@", NamedNode::new_unchecked(RDF_PLAIN_LITERAL))
            ),
            Some(true)
        );
        let en = Literal::new_language_tagged_literal_unchecked("abc", "en");
        assert_eq!(same(&abc, &en), Some(false));
        assert_eq!(
            same(
                &en,
                &Literal::new_language_tagged_literal_unchecked("abc", "EN")
            ),
            Some(true)
        );
        assert_eq!(
            same(
                &en,
                &Literal::new_typed_literal(
                    "abc@en-GB",
                    NamedNode::new_unchecked(RDF_PLAIN_LITERAL)
                )
            ),
            Some(false)
        );
        assert_eq!(
            same(
                &en,
                &Literal::new_typed_literal("abc@EN", NamedNode::new_unchecked(RDF_PLAIN_LITERAL))
            ),
            Some(true)
        );
        // a token with a double space is ill-typed and has no value
        assert_eq!(same(&abc, &typed("a  b", "token")), None);
    }

    #[test]
    fn date_times_compare_as_instants() {
        let z = typed("2000-01-01T12:00:00Z", "dateTime");
        assert_eq!(
            same(&z, &typed("2000-01-01T13:00:00+01:00", "dateTime")),
            Some(true)
        );
        assert_eq!(
            same(&z, &typed("2000-01-01T12:00:00.000Z", "dateTime")),
            Some(true)
        );
        assert_eq!(
            same(&z, &typed("2000-01-01T12:00:00Z", "dateTimeStamp")),
            Some(true)
        );
        assert_eq!(
            same(&z, &typed("2000-01-01T12:00:01Z", "dateTime")),
            Some(false)
        );
        // a local time is not an instant
        assert_eq!(
            same(&z, &typed("2000-01-01T12:00:00", "dateTime")),
            Some(false)
        );
        assert_eq!(
            canonical(&typed("2000-01-01T12:00:00", "dateTimeStamp")),
            None
        );
    }

    #[test]
    fn other_types_compare_their_canonical_forms() {
        assert_eq!(
            same(&Literal::from(true), &typed("1", "boolean")),
            Some(true)
        );
        assert_eq!(
            same(&typed("0", "boolean"), &typed("true", "boolean")),
            Some(false)
        );
        assert_eq!(
            same(&typed("0a", "hexBinary"), &typed("0A", "hexBinary")),
            Some(true)
        );
        assert_eq!(
            same(
                &typed("Cg ==", "base64Binary"),
                &typed("Cg==", "base64Binary")
            ),
            Some(true)
        );
    }

    #[test]
    fn literals_without_a_value_decide_nothing() {
        let bad = typed("abc", "integer");
        assert_eq!(canonical(&bad), None);
        assert_eq!(same(&bad, &bad), None);
        assert_eq!(same(&bad, &typed("1", "integer")), None);
        assert_eq!(canonical(&typed("2000-01-01", "date")), None);
        assert_eq!(canonical(&typed("300", "byte")), None);
        let other = Literal::new_typed_literal("x", NamedNode::new_unchecked("http://ex.org/dt"));
        assert_eq!(same(&other, &other), None);
    }

    #[test]
    fn has_type_reads_the_value() {
        let dt = |l: &str| NamedNode::new_unchecked(format!("{XSD}{l}"));
        assert_eq!(has_type(&typed("01", "integer"), &dt("int")), Some(true));
        assert_eq!(
            has_type(&typed("1.0", "decimal"), &dt("integer")),
            Some(true)
        );
        assert_eq!(
            has_type(&typed("-1", "integer"), &dt("nonNegativeInteger")),
            Some(false)
        );
        assert_eq!(has_type(&typed("1", "float"), &dt("double")), Some(false));
        assert_eq!(
            has_type(&Literal::new_simple_literal("abc"), &dt("token")),
            Some(true)
        );
        assert_eq!(
            has_type(
                &typed("2000-01-01T00:00:00Z", "dateTime"),
                &dt("dateTimeStamp")
            ),
            Some(true)
        );
    }
}
