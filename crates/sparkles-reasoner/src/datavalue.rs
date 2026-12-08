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

use crate::diagnostics::{STRING_TYPES, XSD, decidable_range, in_value_space};
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{Literal, NamedNode};
use sparkles_core::sparql::value::Value;
use sparkles_owl::datatypes::{self, civil_from_days, date_time_parts, days_from_civil};

const RDF_PLAIN_LITERAL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#PlainLiteral";

/// The canonical literal of `lit`'s data value, or `None` when `lit` has no value in the
/// OWL 2 datatype map that this module implements. Two literals have the same value
/// exactly when their canonical literals are equal.
///
/// A lexical form is read as it is, as RDF 1.1 Concepts reads XML Schema and as the OWL 2
/// DL check does ([`sparkles_owl::datatypes::lexical`]), so a number with surrounding
/// whitespace is ill-typed and has no value, and an `xsd:anyURI` value is its string,
/// every character of it significant. A language tag must be a well-formed BCP 47 tag.
///
/// The canonical literal of a number of `owl:real` is an `xsd:integer` when the number is
/// integral and an `xsd:decimal` otherwise, each in its XSD canonical lexical form. That of
/// a string is the simple literal, with a lowercase language tag when it has one, that of
/// an `xsd:dateTime` with a timezone is the same instant in UTC with every digit of its
/// fraction of a second, and the others keep their datatype with a canonical lexical form.
pub fn canonical(lit: &Literal) -> Option<Literal> {
    let lex = lit.value();
    if let Some(lang) = lit.language() {
        // a base direction (RDF 1.2) is outside the OWL 2 datatype map
        if lit.direction().is_some() {
            return None;
        }
        return tagged(lex, lang);
    }
    let dt = lit.datatype();
    let dt = dt.as_str();
    if dt == RDF_PLAIN_LITERAL {
        if datatypes::lexical(dt, lex) != Some(true) {
            return None;
        }
        let (text, lang) = lex.rsplit_once('@')?;
        return if lang.is_empty() {
            Some(Literal::new_simple_literal(text))
        } else {
            tagged(text, lang)
        };
    }
    let local = dt.strip_prefix(XSD)?;
    if matches!(local, "dateTime" | "dateTimeStamp") {
        // read here, since `datatypes::lexical` refuses fractions past eighteen digits
        return date_time(lex, local == "dateTimeStamp");
    }
    if datatypes::lexical(dt, lex) != Some(true) {
        return None;
    }
    match local {
        "decimal" => real(lex, false),
        "double" => match Value::from_typed(lex, xsd::DOUBLE.as_str()) {
            Value::Double(d) => Some(Literal::new_typed_literal(d.to_string(), xsd::DOUBLE)),
            _ => None,
        },
        "float" => match Value::from_typed(lex, xsd::FLOAT.as_str()) {
            Value::Float(f) => Some(Literal::new_typed_literal(f.to_string(), xsd::FLOAT)),
            _ => None,
        },
        l if STRING_TYPES.contains(&l) => Some(Literal::new_simple_literal(lex)),
        "boolean" => Some(Literal::from(matches!(lex, "true" | "1"))),
        "anyURI" => Some(Literal::new_typed_literal(lex, xsd::ANY_URI)),
        "hexBinary" => Some(Literal::new_typed_literal(
            lex.to_ascii_uppercase(),
            xsd::HEX_BINARY,
        )),
        "base64Binary" => {
            // the grammar allows single spaces between characters, which carry no bits
            let mut s = String::with_capacity(lex.len());
            s.extend(lex.chars().filter(|c| *c != ' '));
            Some(Literal::new_typed_literal(s, xsd::BASE_64_BINARY))
        }
        // the integer types, whose lexical check also bounds the value
        _ => real(lex, true),
    }
}

/// An upper bound on the heap bytes that [`canonical`] holds at once for `lit`, beyond
/// the literal itself: the scratch of the lexical check (three times the form for
/// `xsd:base64Binary`), the canonical literal's lexical form and tag, and a constant for
/// the fields of a date-time and the formatting of a number.
pub fn canonical_scratch(lit: &Literal) -> usize {
    let lang = lit.language().map_or(0, str::len);
    lit.value()
        .len()
        .saturating_add(lang)
        .saturating_mul(4)
        .saturating_add(256)
}

/// The canonical literal of a string with a language tag: `None` unless the string is of
/// XML characters and the tag is a well-formed BCP 47 language tag, which the checked
/// constructor decides.
fn tagged(text: &str, lang: &str) -> Option<Literal> {
    if datatypes::lexical(rdf::LANG_STRING.as_str(), text) != Some(true) {
        return None;
    }
    Literal::new_language_tagged_literal(text, lang.to_ascii_lowercase()).ok()
}

/// The canonical literal of an `xsd:dateTime` or, with `stamp`, `xsd:dateTimeStamp`
/// lexical form: the same instant in UTC when the form has a timezone, and the same local
/// time otherwise, with `24:00:00` as midnight of the next day and the fraction of a
/// second without trailing zeros. The fraction keeps every other digit, so two forms are
/// one value exactly when they name the same instant.
fn date_time(lex: &str, stamp: bool) -> Option<Literal> {
    let p = date_time_parts(lex).ok()?;
    if stamp && p.offset.is_none() {
        return None;
    }
    let (whole, frac) = p.seconds.split_once('.').unwrap_or((p.seconds, ""));
    let frac = frac.trim_end_matches('0');
    // the offset is whole minutes, so only the minutes and above move
    let minutes = days_from_civil(p.year, i64::from(p.month), i64::from(p.day)) * 1440
        + i128::from(p.hour) * 60
        + i128::from(p.minute)
        - i128::from(p.offset.unwrap_or(0));
    let (y, m, d) = civil_from_days(minutes.div_euclid(1440));
    let rest = minutes.rem_euclid(1440);
    let year = if y < 0 {
        format!("-{:04}", -y)
    } else {
        format!("{y:04}")
    };
    let dot = if frac.is_empty() { "" } else { "." };
    let zone = if p.offset.is_some() { "Z" } else { "" };
    Some(Literal::new_typed_literal(
        format!(
            "{year}-{m:02}-{d:02}T{:02}:{:02}:{whole}{dot}{frac}{zone}",
            rest / 60,
            rest % 60
        ),
        xsd::DATE_TIME,
    ))
}

/// The canonical literal of a number of `owl:real` read exactly from a decimal (or, with
/// `integer`, an integer) lexical form: an `xsd:integer` when it is integral and an
/// `xsd:decimal` otherwise.
fn real(lex: &str, integer: bool) -> Option<Literal> {
    if integer && lex.contains('.') {
        return None;
    }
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
/// decided. Membership is read from the same value as [`canonical`], so an explicitly
/// typed `rdf:PlainLiteral` is a string or a language-tagged string, and a literal that
/// [`canonical`] finds ill-typed is in no value space. Unlike the datatype check, which
/// treats `xsd:double` and `xsd:float` as one family so that it never reports a value it
/// cannot place, a value of one of them is never in the other.
pub fn has_type(lit: &Literal, datatype: &NamedNode) -> Option<bool> {
    let float = |d: &str| d == xsd::DOUBLE.as_str() || d == xsd::FLOAT.as_str();
    let own = lit.datatype();
    let range = datatype.as_str();
    if !decidable_range(range) || !decidable_range(own.as_str()) {
        return None;
    }
    if lit.language().is_none() && float(own.as_str()) && float(range) && own.as_str() != range {
        // well-typed or not, the value is not one of the other floating-point type
        return Some(false);
    }
    let Some(value) = canonical(lit) else {
        // an ill-typed literal denotes no value, which is in no value space
        return Some(false);
    };
    if value.language().is_none() && value.datatype() == xsd::DATE_TIME {
        // decided here, since the datatype check reads date-times with a parser that
        // refuses fractions past eighteen digits
        return Some(match range.strip_prefix(XSD) {
            Some("dateTime") => true,
            Some("dateTimeStamp") => value.value().ends_with('Z'),
            _ => false,
        });
    }
    in_value_space(&value, range)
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

    #[test]
    fn surrounding_whitespace_makes_numbers_ill_typed() {
        for lit in [
            typed(" 1 ", "long"),
            typed(" 1", "int"),
            typed("1 ", "integer"),
            typed("1.0 ", "decimal"),
            typed(" 1E0", "double"),
            typed("1 ", "float"),
            typed(" true", "boolean"),
            typed("0A ", "hexBinary"),
            typed(" 2000-01-01T00:00:00Z", "dateTime"),
        ] {
            assert_eq!(canonical(&lit), None, "{lit}");
            assert_eq!(same(&lit, &lit), None, "{lit}");
        }
    }

    #[test]
    fn any_uris_keep_every_character() {
        let nbsp = typed("urn:a\u{A0}b", "anyURI");
        let space = typed("urn:a b", "anyURI");
        assert_eq!(same(&nbsp, &space), Some(false));
        assert_eq!(same(&space, &typed("urn:a  b", "anyURI")), Some(false));
        assert_eq!(same(&space, &typed(" urn:a b", "anyURI")), Some(false));
        assert_eq!(same(&space, &typed("urn:a b", "anyURI")), Some(true));
        assert_eq!(canonical(&nbsp), Some(nbsp.clone()));
    }

    #[test]
    fn base64_padding_carries_no_bits() {
        assert_eq!(canonical(&typed("AR==", "base64Binary")), None);
        assert_eq!(canonical(&typed("AB=", "base64Binary")), None);
        assert_eq!(
            canonical(&typed("AQ==", "base64Binary")),
            Some(typed("AQ==", "base64Binary"))
        );
        assert_eq!(
            same(
                &typed("AR==", "base64Binary"),
                &typed("AQ==", "base64Binary")
            ),
            None
        );
        // single spaces between characters only
        assert_eq!(
            canonical(&typed("A Q==", "base64Binary")),
            Some(typed("AQ==", "base64Binary"))
        );
        assert_eq!(canonical(&typed("A  Q==", "base64Binary")), None);
        assert_eq!(canonical(&typed(" AQ==", "base64Binary")), None);
    }

    #[test]
    fn date_times_keep_every_digit_of_their_fractions() {
        let z = typed("2000-01-01T00:00:00.0000000000000000001Z", "dateTime");
        let plus = typed("2000-01-01T01:00:00.0000000000000000001+01:00", "dateTime");
        assert_eq!(same(&z, &plus), Some(true));
        assert_eq!(canonical(&plus), Some(z.clone()));
        assert_eq!(
            same(
                &z,
                &typed("2000-01-01T00:00:00.00000000000000000010Z", "dateTimeStamp")
            ),
            Some(true)
        );
        assert_eq!(
            same(
                &z,
                &typed("2000-01-01T00:00:00.0000000000000000002Z", "dateTime")
            ),
            Some(false)
        );
        // the offset moves the date, and 24:00:00 is midnight of the next day
        assert_eq!(
            canonical(&typed("2000-03-01T00:30:00+01:00", "dateTime")),
            Some(typed("2000-02-29T23:30:00Z", "dateTime"))
        );
        assert_eq!(
            same(
                &typed("1999-12-31T24:00:00Z", "dateTime"),
                &typed("2000-01-01T00:00:00Z", "dateTime")
            ),
            Some(true)
        );
        assert_eq!(
            canonical(&typed("-0001-01-01T00:00:00-01:00", "dateTime")),
            Some(typed("-0001-01-01T01:00:00Z", "dateTime"))
        );
        assert_eq!(
            canonical(&typed("0000-01-01T00:00:00+00:01", "dateTime")),
            Some(typed("-0001-12-31T23:59:00Z", "dateTime"))
        );
        assert_eq!(canonical(&typed("2000-02-30T00:00:00Z", "dateTime")), None);
    }

    #[test]
    fn plain_literal_tags_are_well_formed_language_tags() {
        let pl =
            |s: &str| Literal::new_typed_literal(s, NamedNode::new_unchecked(RDF_PLAIN_LITERAL));
        assert_eq!(canonical(&pl("abc@en-a")), None);
        assert_eq!(
            canonical(&pl("abc@en-a-bbb")).map(|l| l.language().map(str::to_string)),
            Some(Some("en-a-bbb".into()))
        );
        assert_eq!(canonical(&pl("abc")), None);
        assert_eq!(
            canonical(&Literal::new_language_tagged_literal_unchecked(
                "abc", "en-a"
            )),
            None
        );
    }

    #[test]
    fn plain_literal_membership_reads_the_value() {
        let dt = |l: &str| NamedNode::new_unchecked(format!("{XSD}{l}"));
        let pl =
            |s: &str| Literal::new_typed_literal(s, NamedNode::new_unchecked(RDF_PLAIN_LITERAL));
        let plain = NamedNode::new_unchecked(RDF_PLAIN_LITERAL);
        let lang = rdf::LANG_STRING.into_owned();
        let untagged = pl("abc@");
        let tagged = pl("abc@en");
        assert_eq!(has_type(&untagged, &dt("token")), Some(true));
        assert_eq!(has_type(&untagged, &dt("string")), Some(true));
        assert_eq!(has_type(&untagged, &plain), Some(true));
        assert_eq!(has_type(&untagged, &lang), Some(false));
        assert_eq!(has_type(&pl(" abc@"), &dt("token")), Some(false));
        assert_eq!(has_type(&tagged, &lang), Some(true));
        assert_eq!(has_type(&tagged, &plain), Some(true));
        assert_eq!(has_type(&tagged, &dt("string")), Some(false));
        assert_eq!(has_type(&tagged, &dt("token")), Some(false));
        assert_eq!(has_type(&pl("abc@en-a"), &plain), Some(false));
        // membership and equality read one value
        assert_eq!(has_type(&typed(" 1 ", "int"), &dt("int")), Some(false));
        assert_eq!(
            has_type(
                &typed("2000-01-01T00:00:00.0000000000000000001Z", "dateTime"),
                &dt("dateTimeStamp")
            ),
            Some(true)
        );
        assert_eq!(
            has_type(
                &typed("2000-01-01T00:00:00.0000000000000000001", "dateTime"),
                &dt("dateTimeStamp")
            ),
            Some(false)
        );
        assert_eq!(has_type(&typed("1", "integer"), &dt("date")), None);
        assert_eq!(has_type(&typed("x", "date"), &dt("string")), None);
    }
}
