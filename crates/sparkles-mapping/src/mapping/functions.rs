//! The functions of RML function maps and YARRRML `fn` entries (spec F19 §7.3): a fixed
//! table of GREL and IDLab functions, under the IRIs and parameter predicates of their
//! published FnO descriptions, and Sparkles' own `urn:x-sparkles:fn:` functions, which
//! name SPARQL 1.1 functions and the RDF 1.2 language functions with the parameters
//! `urn:x-sparkles:fn:arg1`, `arg2` and so on. Any other function fails when
//! the mapping is read, with the suggestion to use a CONSTRUCT template, where every
//! SPARQL function is available.

use super::source::{Cell, Dt};
use oxrdf::vocab::xsd;
use oxrdf::{BaseDirection, BlankNode, Literal, NamedNode, Term};
use std::borrow::Cow;

pub const GREL: &str = "http://users.ugent.be/~bjdmeest/function/grel.ttl#";
pub const IDLAB: &str = "https://w3id.org/imec/idlab/function#";
pub const SPK: &str = "urn:x-sparkles:fn:";

/// A function of the table: its IRI, its parameter predicates (required first) and how
/// many are required.
pub struct Function {
    pub iri: String,
    pub params: Vec<String>,
    pub required: usize,
    /// whether the first parameter takes every value of a multi-valued argument
    pub list: bool,
    pub description: &'static str,
}

fn g(s: &str) -> String {
    format!("{GREL}{s}")
}

fn i(s: &str) -> String {
    format!("{IDLAB}{s}")
}

/// Every function, for `sparkles map check --functions`.
pub fn table() -> Vec<Function> {
    let f = |iri: String, params: &[String], required: usize, description: &'static str| Function {
        iri,
        params: params.to_vec(),
        required,
        list: false,
        description,
    };
    let v = g("valueParameter");
    let mut out = vec![
        f(
            g("toUpperCase"),
            std::slice::from_ref(&v),
            1,
            "the string in upper case",
        ),
        f(
            g("toLowerCase"),
            std::slice::from_ref(&v),
            1,
            "the string in lower case",
        ),
        f(
            g("string_toTitlecase"),
            std::slice::from_ref(&v),
            1,
            "each word with an upper-case first letter",
        ),
        f(
            g("string_trim"),
            std::slice::from_ref(&v),
            1,
            "the string without leading and trailing white space",
        ),
        f(
            g("string_length"),
            std::slice::from_ref(&v),
            1,
            "the number of characters, as xsd:integer",
        ),
        f(
            g("string_startsWith"),
            &[v.clone(), g("string_sub")],
            2,
            "whether the string starts with the other, as xsd:boolean",
        ),
        f(
            g("string_endsWith"),
            &[v.clone(), g("string_sub")],
            2,
            "whether the string ends with the other, as xsd:boolean",
        ),
        f(
            g("string_contains"),
            &[v.clone(), g("string_sub")],
            2,
            "whether the string contains the other, as xsd:boolean",
        ),
        f(
            g("string_indexOf"),
            &[v.clone(), g("string_sub")],
            2,
            "the first character index of the other string, or -1",
        ),
        f(
            g("string_lastIndexOf"),
            &[v.clone(), g("string_sub")],
            2,
            "the last character index of the other string, or -1",
        ),
        f(
            g("string_substring"),
            &[v.clone(), g("param_int_i_from"), g("param_int_i_opt_to")],
            2,
            "the characters from an index up to an optional end index",
        ),
        f(
            g("string_replace"),
            &[v.clone(), g("p_string_find"), g("p_string_replace")],
            3,
            "the string with every occurrence of a substring replaced",
        ),
        f(
            g("string_chomp"),
            &[v.clone(), g("p_string_sep")],
            2,
            "the string without the given suffix",
        ),
        f(
            g("string_split"),
            &[v.clone(), g("p_string_sep")],
            2,
            "the parts between separators, one value each",
        ),
        f(
            g("string_md5"),
            std::slice::from_ref(&v),
            1,
            "the MD5 digest in hexadecimal",
        ),
        f(
            g("string_sha1"),
            std::slice::from_ref(&v),
            1,
            "the SHA-1 digest in hexadecimal",
        ),
        f(
            g("escape"),
            &[v.clone(), g("modeParameter")],
            2,
            "the string escaped for html, xml, csv, url or javascript",
        ),
        f(
            g("controls_if"),
            &[g("bool_b"), g("any_true"), g("any_false")],
            2,
            "the second argument when the first is true, else the third",
        ),
        f(
            g("boolean_not"),
            &[g("bool_b")],
            1,
            "the negation of a boolean",
        ),
        f(
            i("equal"),
            &[v.clone(), g("valueParameter2")],
            2,
            "whether the two strings are equal, as xsd:boolean",
        ),
        f(
            i("notEqual"),
            &[v.clone(), g("valueParameter2")],
            2,
            "whether the two strings differ, as xsd:boolean",
        ),
        f(
            i("trueCondition"),
            &[i("strBoolean"), i("str")],
            2,
            "the string when the condition is true, else no value",
        ),
        f(
            i("stringContainsOtherString"),
            &[i("str"), i("otherStr"), i("delimiter")],
            3,
            "whether the delimited list contains the other string",
        ),
        f(
            i("concat"),
            &[i("str"), i("otherStr"), i("delimiter")],
            2,
            "the two strings joined with an optional delimiter",
        ),
        f(
            i("isNull"),
            &[i("str")],
            0,
            "whether the value is missing, as xsd:boolean",
        ),
        f(
            i("slugify"),
            &[i("str")],
            1,
            "the string as a lower-case slug of letters, digits and hyphens",
        ),
    ];
    out.push(Function {
        iri: g("array_join"),
        params: vec![g("p_array_a"), g("p_string_sep")],
        required: 1,
        list: true,
        description: "every value of the argument joined with a separator",
    });
    out.push(Function {
        iri: g("other_coalesce"),
        params: vec![g("p_any_rep_e")],
        required: 0,
        list: true,
        description: "the first value of the argument",
    });
    for (k, n, d) in SPK_FUNCTIONS {
        let params: Vec<String> = (1..=*n).map(|j| format!("{SPK}arg{j}")).collect();
        out.push(Function {
            iri: format!("{SPK}{k}"),
            required: match *k {
                "SUBSTR" | "REGEX" => 2,
                "REPLACE" => 3,
                "CONCAT" | "COALESCE" | "BNODE" => 0,
                "ROUND" | "ABS" | "CEIL" | "FLOOR" => 1,
                _ => *n,
            },
            params,
            list: false,
            description: d,
        });
    }
    out
}

/// The SPARQL functions of `urn:x-sparkles:fn:`, with their arity.
const SPK_FUNCTIONS: &[(&str, usize, &str)] = &[
    ("YEAR", 1, "SPARQL YEAR"),
    ("MONTH", 1, "SPARQL MONTH"),
    ("DAY", 1, "SPARQL DAY"),
    ("HOURS", 1, "SPARQL HOURS"),
    ("MINUTES", 1, "SPARQL MINUTES"),
    ("SECONDS", 1, "SPARQL SECONDS"),
    ("TZ", 1, "SPARQL TZ"),
    ("TIMEZONE", 1, "SPARQL TIMEZONE"),
    ("STR", 1, "SPARQL STR"),
    ("LANG", 1, "SPARQL LANG"),
    ("LANGDIR", 1, "SPARQL LANGDIR"),
    ("hasLANG", 1, "SPARQL hasLANG"),
    ("hasLANGDIR", 1, "SPARQL hasLANGDIR"),
    ("LANGMATCHES", 2, "SPARQL LANGMATCHES"),
    ("DATATYPE", 1, "SPARQL DATATYPE"),
    ("STRLANG", 2, "SPARQL STRLANG"),
    ("STRLANGDIR", 3, "SPARQL STRLANGDIR"),
    ("STRDT", 2, "SPARQL STRDT"),
    ("BOUND", 1, "SPARQL BOUND"),
    ("ISIRI", 1, "SPARQL ISIRI"),
    ("ISURI", 1, "SPARQL ISURI"),
    ("ISBLANK", 1, "SPARQL ISBLANK"),
    ("ISLITERAL", 1, "SPARQL ISLITERAL"),
    ("ISNUMERIC", 1, "SPARQL ISNUMERIC"),
    ("SAMETERM", 2, "SPARQL SAMETERM"),
    ("REGEX", 3, "SPARQL REGEX"),
    ("SHA384", 1, "SPARQL SHA384"),
    ("COALESCE", 8, "SPARQL COALESCE"),
    ("IF", 3, "SPARQL IF"),
    ("UCASE", 1, "SPARQL UCASE"),
    ("LCASE", 1, "SPARQL LCASE"),
    ("STRLEN", 1, "SPARQL STRLEN"),
    (
        "SUBSTR",
        3,
        "SPARQL SUBSTR (1-based start, optional length)",
    ),
    ("CONCAT", 8, "SPARQL CONCAT of up to eight arguments"),
    (
        "REPLACE",
        4,
        "SPARQL REPLACE with a regular expression and optional flags",
    ),
    ("STRBEFORE", 2, "SPARQL STRBEFORE"),
    ("STRAFTER", 2, "SPARQL STRAFTER"),
    ("CONTAINS", 2, "SPARQL CONTAINS"),
    ("STRSTARTS", 2, "SPARQL STRSTARTS"),
    ("STRENDS", 2, "SPARQL STRENDS"),
    ("ENCODE_FOR_URI", 1, "SPARQL ENCODE_FOR_URI"),
    ("MD5", 1, "SPARQL MD5"),
    ("SHA1", 1, "SPARQL SHA1"),
    ("SHA256", 1, "SPARQL SHA256"),
    ("SHA512", 1, "SPARQL SHA512"),
    ("ABS", 1, "SPARQL ABS"),
    ("CEIL", 1, "SPARQL CEIL"),
    ("FLOOR", 1, "SPARQL FLOOR"),
    ("ROUND", 1, "SPARQL ROUND"),
    ("IRI", 1, "SPARQL IRI, relative to the mapping's base IRI"),
    ("URI", 1, "SPARQL URI, the same as IRI"),
    (
        "BNODE",
        1,
        "SPARQL BNODE: a new blank node, or one node per string within a row",
    ),
    ("RAND", 0, "SPARQL RAND, a new number for each row"),
    ("NOW", 0, "SPARQL NOW, one time for the whole run"),
    ("UUID", 0, "SPARQL UUID, a new IRI for each row"),
    ("STRUUID", 0, "SPARQL STRUUID, a new string for each row"),
];

/// Functions that read the run: its base IRI, its time, its random seed, or the row.
pub(super) fn run_function(iri: &str) -> bool {
    row_function(iri) || matches!(iri.strip_prefix(SPK), Some("IRI" | "URI" | "NOW"))
}

/// Functions whose value belongs to one row of one source.
pub(super) fn row_function(iri: &str) -> bool {
    matches!(
        iri.strip_prefix(SPK),
        Some("BNODE" | "RAND" | "UUID" | "STRUUID")
    )
}

/// A function call of a mapping: its term map, and its position among the term map's
/// calls. A parent's subject compiled again for a join has the same calls.
#[derive(Clone, Copy, Debug)]
pub(super) struct CallSite {
    pub term_map: usize,
    pub call: usize,
}

/// The row a call is evaluated for.
#[derive(Clone, Copy, Debug)]
pub(super) struct CallRow {
    pub source: usize,
    /// the row's number in its source, from 1
    pub row: u64,
}

/// What is fixed for one run of a mapping. The random functions derive their values from
/// the seed, the call and the row, so a row read twice for a join gives the same value.
pub(super) struct RunContext {
    seed: [u8; 32],
    now: Term,
}

impl RunContext {
    pub(super) fn new() -> RunContext {
        use std::hash::BuildHasher;
        // the standard library takes the keys of its hashers from the operating system
        let (a, b) = (std::hash::RandomState::new(), std::hash::RandomState::new());
        let mut seed = [0u8; 32];
        for (i, chunk) in seed.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            let keyed = if i % 2 == 0 { &a } else { &b };
            chunk.copy_from_slice(&keyed.hash_one(i).to_le_bytes());
        }
        RunContext {
            seed,
            now: Literal::new_typed_literal(
                oxsdatatypes::DateTime::now().to_string(),
                xsd::DATE_TIME,
            )
            .into(),
        }
    }

    fn random(&self, site: CallSite, at: CallRow) -> [u8; 32] {
        use sha2::Digest;
        let mut h = sha2::Sha256::new();
        h.update(self.seed);
        for n in [
            site.term_map as u64,
            site.call as u64,
            at.source as u64,
            at.row,
        ] {
            h.update(n.to_le_bytes());
        }
        let mut out = [0u8; 32];
        for (o, b) in out.iter_mut().zip(h.finalize().iter()) {
            *o = *b;
        }
        out
    }

    /// Call a [`run_function`]. An argument without a value is `None`, and `args` is
    /// empty for a call without parameters. `base` resolves relative IRIs.
    pub(super) fn call(
        &self,
        iri: &str,
        args: &[Option<Term>],
        base: Option<&str>,
        site: CallSite,
        at: CallRow,
    ) -> Result<Option<Term>, String> {
        let name = iri.strip_prefix(SPK).ok_or("expected SPARQL function")?;
        Ok(Some(match name {
            "IRI" | "URI" => match args.first().and_then(Option::as_ref) {
                None => return Ok(None),
                Some(t @ Term::NamedNode(_)) => t.clone(),
                Some(t) => resolve(plain_string(name, t)?, base)?.into(),
            },
            "BNODE" => match args.first() {
                None => {
                    let (map, call) = (site.term_map, site.call);
                    BlankNode::new_unchecked(format!("u{map}c{call}n{}r{}", at.source, at.row))
                        .into()
                }
                Some(None) => return Ok(None),
                Some(Some(t)) => {
                    let mut label = format!("n{}r{}x", at.source, at.row);
                    escape_label(plain_string(name, t)?, &mut label);
                    BlankNode::new_unchecked(label).into()
                }
            },
            "NOW" => self.now.clone(),
            "RAND" => {
                let bits = self.random(site, at)[..8]
                    .iter()
                    .fold(0u64, |n, b| (n << 8) | u64::from(*b));
                // 53 bits fill the mantissa, so the number is below 1
                let x = (bits >> 11) as f64 / (1u64 << 53) as f64;
                Literal::new_typed_literal(super::source::canonical_double(x), xsd::DOUBLE).into()
            }
            "UUID" => {
                NamedNode::new_unchecked(format!("urn:uuid:{}", uuid(self.random(site, at)))).into()
            }
            "STRUUID" => Literal::new_simple_literal(uuid(self.random(site, at))).into(),
            _ => return Err(format!("unknown run function <{iri}>")),
        }))
    }
}

/// `s` as an IRI, resolved against `base` when it is relative.
fn resolve(s: &str, base: Option<&str>) -> Result<NamedNode, String> {
    if oxiri::Iri::parse(s).is_ok() {
        return Ok(NamedNode::new_unchecked(s));
    }
    let Some(base) = base else {
        return Err(format!(
            "{s:?} is not an absolute IRI, and the mapping has no base IRI"
        ));
    };
    oxiri::Iri::parse(base)
        .and_then(|b| b.resolve(s))
        .map(|iri| NamedNode::new_unchecked(iri.into_inner()))
        .map_err(|e| format!("{s:?} does not resolve against the base {base}: {e}"))
}

/// A version 4 UUID from random bytes.
fn uuid(random: [u8; 32]) -> String {
    let mut b = [0u8; 16];
    b.copy_from_slice(&random[..16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// Append `s` to a blank node label, with every byte a label may not hold escaped.
pub(super) fn escape_label(s: &str, out: &mut String) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("_{b:02x}"));
        }
    }
}

/// The function of the table with `iri`.
pub fn lookup(iri: &str) -> Option<Function> {
    table().into_iter().find(|f| f.iri == iri)
}

fn boolean(b: bool) -> Cell<'static> {
    Cell {
        lex: Cow::Borrowed(if b { "true" } else { "false" }),
        dt: Dt::Boolean,
    }
}

fn int(n: i64) -> Cell<'static> {
    Cell {
        lex: Cow::Owned(n.to_string()),
        dt: Dt::Integer,
    }
}

fn text(s: String) -> Cell<'static> {
    Cell {
        lex: Cow::Owned(s),
        dt: Dt::Str,
    }
}

fn hexdigest<D: sha2::Digest>(s: &str) -> String {
    let mut h = D::new();
    h.update(s.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn char_index(hay: &str, byte: Option<usize>) -> i64 {
    byte.map_or(-1, |b| hay[..b].chars().count() as i64)
}

fn number(s: &str) -> Result<f64, String> {
    s.trim()
        .parse::<f64>()
        .map_err(|_| format!("{s:?} is not a number"))
}

fn num_cell(x: f64, integer_input: bool) -> Cell<'static> {
    if integer_input && x.fract() == 0.0 && x.abs() < 9.0e15 {
        int(x as i64)
    } else {
        Cell {
            lex: Cow::Owned(super::source::canonical_double(x)),
            dt: Dt::Double,
        }
    }
}

fn temporal(name: &str, s: &str) -> Result<Cell<'static>, String> {
    use oxsdatatypes::{Date, DateTime, Decimal, Time};
    let (year, month, day, hour, minute, second, zone, offset) =
        if let Ok(d) = s.parse::<DateTime>() {
            (
                d.year(),
                d.month(),
                d.day(),
                d.hour(),
                d.minute(),
                d.second(),
                d.timezone(),
                d.timezone_offset(),
            )
        } else if let Ok(d) = s.parse::<Date>() {
            if matches!(name, "HOURS" | "MINUTES" | "SECONDS") {
                return Err(format!("{name} needs a time or dateTime"));
            }
            (
                d.year(),
                d.month(),
                d.day(),
                0,
                0,
                Decimal::from(0),
                d.timezone(),
                d.timezone_offset(),
            )
        } else if let Ok(t) = s.parse::<Time>() {
            if matches!(name, "YEAR" | "MONTH" | "DAY") {
                return Err(format!("{name} needs a date or dateTime"));
            }
            (
                0,
                0,
                0,
                t.hour(),
                t.minute(),
                t.second(),
                t.timezone(),
                t.timezone_offset(),
            )
        } else {
            return Err(format!(
                "{name} needs an XSD date, time or dateTime, got {s:?}"
            ));
        };
    Ok(match name {
        "YEAR" => int(year),
        "MONTH" => int(month.into()),
        "DAY" => int(day.into()),
        "HOURS" => int(hour.into()),
        "MINUTES" => int(minute.into()),
        "SECONDS" => Cell {
            lex: Cow::Owned(second.to_string()),
            dt: Dt::Decimal,
        },
        "TZ" => text(offset.map(|z| z.to_string()).unwrap_or_default()),
        "TIMEZONE" => Cell {
            lex: Cow::Owned(zone.ok_or("TIMEZONE needs a timezone")?.to_string()),
            dt: Dt::Other(oxrdf::vocab::xsd::DAY_TIME_DURATION.into_owned()),
        },
        _ => unreachable!(),
    })
}

fn plain_string<'a>(name: &str, term: &'a Term) -> Result<&'a str, String> {
    match term {
        Term::Literal(l) if l.datatype() == xsd::STRING => Ok(l.value()),
        _ => Err(format!("{name} needs a plain string, got {term}")),
    }
}

/// These functions observe RDF term identity, including language, datatype
/// and blank node status. The lexical-only FnO interface loses that information.
pub(super) fn term_function(iri: &str) -> bool {
    matches!(
        iri.strip_prefix(SPK),
        Some(
            "STR"
                | "DATATYPE"
                | "LANG"
                | "LANGDIR"
                | "hasLANG"
                | "hasLANGDIR"
                | "STRLANGDIR"
                | "ISIRI"
                | "ISURI"
                | "ISBLANK"
                | "ISLITERAL"
                | "ISNUMERIC"
                | "SAMETERM"
                | "BOUND"
        )
    )
}

/// Only callers that explicitly need lexical values should flatten an RDF
/// result. In particular, DATATYPE returns a named node to an enclosing call.
pub(super) fn lexical(t: &Term) -> Cell<'_> {
    match t {
        Term::Literal(l) => Cell {
            lex: Cow::Borrowed(l.value()),
            dt: Dt::of_literal(l),
        },
        Term::NamedNode(n) => Cell::str(n.as_str()),
        Term::BlankNode(b) => Cell::str(b.as_str()),
        #[allow(unreachable_patterns)]
        _ => text(t.to_string()),
    }
}

pub(super) fn call_terms(iri: &str, args: &[Option<Term>]) -> Result<Option<Term>, String> {
    let name = iri.strip_prefix(SPK).ok_or("expected SPARQL function")?;
    let first = args.first().and_then(Option::as_ref);
    let boolean = |value: bool| Term::Literal(Literal::from(value));
    if name == "BOUND" {
        return Ok(Some(boolean(first.is_some())));
    }
    let Some(t) = first else {
        return Ok(None);
    };
    let literal = || match t {
        Term::Literal(l) => Ok(l),
        _ => Err(format!("{name} requires a literal")),
    };
    Ok(Some(match name {
        "STR" => Term::Literal(Literal::new_simple_literal(match t {
            Term::NamedNode(n) => n.as_str(),
            Term::Literal(l) => l.value(),
            _ => return Err("STR requires an IRI or literal".into()),
        })),
        "LANG" => Term::Literal(Literal::new_simple_literal(
            literal()?.language().unwrap_or_default(),
        )),
        "LANGDIR" => Term::Literal(Literal::new_simple_literal(match literal()?.direction() {
            Some(BaseDirection::Ltr) => "ltr",
            Some(BaseDirection::Rtl) => "rtl",
            None => "",
        })),
        "hasLANG" => boolean(matches!(t, Term::Literal(l) if l.language().is_some())),
        "hasLANGDIR" => boolean(matches!(t, Term::Literal(l) if l.direction().is_some())),
        "STRLANGDIR" => {
            let [Some(value), Some(language), Some(direction)] = args else {
                return Ok(None);
            };
            let direction = match plain_string(name, direction)? {
                "ltr" => BaseDirection::Ltr,
                "rtl" => BaseDirection::Rtl,
                _ => return Err("STRLANGDIR needs direction ltr or rtl".into()),
            };
            Term::Literal(
                Literal::new_directional_language_tagged_literal(
                    plain_string(name, value)?,
                    plain_string(name, language)?,
                    direction,
                )
                .map_err(|e| e.to_string())?,
            )
        }
        "DATATYPE" => Term::NamedNode(literal()?.datatype().into_owned()),
        "ISIRI" | "ISURI" => boolean(t.is_named_node()),
        "ISBLANK" => boolean(t.is_blank_node()),
        "ISLITERAL" => boolean(t.is_literal()),
        "ISNUMERIC" => boolean(matches!(t, Term::Literal(l) if
            sparkles_core::sparql::value::Value::from_literal(l).is_numeric() && sparkles_core::xsd::is_valid(l))),
        "SAMETERM" => {
            let Some(other) = args.get(1).and_then(Option::as_ref) else {
                return Ok(None);
            };
            boolean(t == other)
        }
        _ => return Err(format!("unknown term function <{iri}>")),
    }))
}

/// Call function `iri` with its arguments: for each parameter of the table, its values
/// (none when the argument is missing or NULL). Returns the values of the result, none
/// for NULL.
pub fn call(iri: &str, args: &[Vec<String>]) -> Result<Vec<Cell<'static>>, String> {
    let a = |k: usize| args.get(k).and_then(|v| v.first()).map(String::as_str);
    let need = |k: usize| a(k).ok_or_else(|| "a required argument has no value".to_string());
    if let Some(name) = iri.strip_prefix(GREL) {
        if name != "controls_if"
            && name != "other_coalesce"
            && name != "array_join"
            && a(0).is_none()
        {
            return Ok(Vec::new());
        }
        return Ok(match name {
            "toUpperCase" => vec![text(need(0)?.to_uppercase())],
            "toLowerCase" => vec![text(need(0)?.to_lowercase())],
            "string_toTitlecase" => {
                let mut out = String::new();
                let mut start = true;
                for c in need(0)?.chars() {
                    if c.is_whitespace() {
                        start = true;
                        out.push(c);
                    } else if start {
                        out.extend(c.to_uppercase());
                        start = false;
                    } else {
                        out.extend(c.to_lowercase());
                    }
                }
                vec![text(out)]
            }
            "string_trim" => vec![text(need(0)?.trim().to_string())],
            "string_length" => vec![int(need(0)?.chars().count() as i64)],
            "string_startsWith" => vec![boolean(need(0)?.starts_with(need(1)?))],
            "string_endsWith" => vec![boolean(need(0)?.ends_with(need(1)?))],
            "string_contains" => vec![boolean(need(0)?.contains(need(1)?))],
            "string_indexOf" => {
                let s = need(0)?;
                vec![int(char_index(s, s.find(need(1)?)))]
            }
            "string_lastIndexOf" => {
                let s = need(0)?;
                vec![int(char_index(s, s.rfind(need(1)?)))]
            }
            "string_substring" => {
                let chars: Vec<char> = need(0)?.chars().collect();
                let len = chars.len() as i64;
                let idx = |s: &str| -> Result<i64, String> {
                    s.trim()
                        .parse::<i64>()
                        .map_err(|_| format!("{s:?} is not an integer"))
                };
                let norm = |v: i64| if v < 0 { (len + v).max(0) } else { v.min(len) };
                let from = norm(idx(need(1)?)?);
                let to = match a(2) {
                    Some(t) => norm(idx(t)?),
                    None => len,
                };
                vec![text(
                    chars[from as usize..to.max(from) as usize].iter().collect(),
                )]
            }
            "string_replace" => vec![text(need(0)?.replace(need(1)?, need(2)?))],
            "string_chomp" => {
                let s = need(0)?;
                vec![text(s.strip_suffix(need(1)?).unwrap_or(s).to_string())]
            }
            "string_split" => {
                let sep = need(1)?;
                if sep.is_empty() {
                    return Err("the separator is empty".into());
                }
                need(0)?.split(sep).map(|p| text(p.to_string())).collect()
            }
            "string_md5" => vec![text(hexdigest::<md5::Md5>(need(0)?))],
            "string_sha1" => vec![text(hexdigest::<sha1::Sha1>(need(0)?))],
            "escape" => {
                let s = need(0)?;
                vec![text(match need(1)? {
                    "html" | "xml" => s
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                        .replace('"', "&quot;")
                        .replace('\'', "&#39;"),
                    "csv" => {
                        if s.contains([',', '"', '\n', '\r']) {
                            format!("\"{}\"", s.replace('"', "\"\""))
                        } else {
                            s.to_string()
                        }
                    }
                    "url" => {
                        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC)
                            .to_string()
                    }
                    "javascript" => s
                        .replace('\\', "\\\\")
                        .replace('"', "\\\"")
                        .replace('\'', "\\'")
                        .replace('\n', "\\n")
                        .replace('\r', "\\r")
                        .replace('\t', "\\t"),
                    m => {
                        return Err(format!(
                            "escape mode {m:?} is not html, xml, csv, url or javascript"
                        ));
                    }
                })]
            }
            "controls_if" => {
                let cond = a(0).is_some_and(|b| b == "true" || b == "1");
                let pick = if cond { 1 } else { 2 };
                args.get(pick)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(text)
                    .collect()
            }
            "boolean_not" => vec![boolean(!(need(0)? == "true" || need(0)? == "1"))],
            "array_join" => {
                let sep = a(1).unwrap_or("");
                let items = args.first().cloned().unwrap_or_default();
                if items.is_empty() {
                    Vec::new()
                } else {
                    vec![text(items.join(sep))]
                }
            }
            "other_coalesce" => a(0).map(|s| vec![text(s.to_string())]).unwrap_or_default(),
            _ => return Err(format!("unknown function <{iri}>")),
        });
    }
    if let Some(name) = iri.strip_prefix(IDLAB) {
        return Ok(match name {
            "equal" => vec![boolean(a(0) == a(1))],
            "notEqual" => vec![boolean(a(0) != a(1))],
            "trueCondition" => {
                if a(0) == Some("true") {
                    a(1).map(|s| vec![text(s.to_string())]).unwrap_or_default()
                } else {
                    Vec::new()
                }
            }
            "stringContainsOtherString" => {
                let (Some(s), Some(o)) = (a(0), a(1)) else {
                    return Ok(vec![boolean(false)]);
                };
                let d = a(2).unwrap_or(" ");
                vec![boolean(s.split(d).any(|p| p == o))]
            }
            "concat" => {
                let (Some(s), Some(o)) = (a(0), a(1)) else {
                    return Ok(Vec::new());
                };
                vec![text(format!("{s}{}{o}", a(2).unwrap_or("")))]
            }
            "isNull" => vec![boolean(a(0).is_none())],
            "slugify" => {
                let Some(s) = a(0) else { return Ok(Vec::new()) };
                let mut out = String::new();
                let mut dash = false;
                for c in s.to_lowercase().chars() {
                    if c.is_alphanumeric() {
                        out.push(c);
                        dash = false;
                    } else if !dash && !out.is_empty() {
                        out.push('-');
                        dash = true;
                    }
                }
                vec![text(out.trim_end_matches('-').to_string())]
            }
            _ => return Err(format!("unknown function <{iri}>")),
        });
    }
    if let Some(name) = iri.strip_prefix(SPK) {
        if run_function(iri) {
            return Err(format!("{name} needs the run of a mapping"));
        }
        if term_function(iri) {
            let terms: Vec<_> = args
                .iter()
                .map(|values| {
                    values
                        .first()
                        .map(|s| oxrdf::Literal::new_simple_literal(s.as_str()).into())
                })
                .collect();
            return Ok(call_terms(iri, &terms)?
                .into_iter()
                .map(|term| {
                    let cell = lexical(&term);
                    Cell {
                        lex: Cow::Owned(cell.lex.into_owned()),
                        dt: cell.dt,
                    }
                })
                .collect());
        }
        if !matches!(name, "CONCAT" | "COALESCE") && a(0).is_none() {
            return Ok(Vec::new());
        }
        let s0 = || need(0);
        return Ok(match name {
            "YEAR" | "MONTH" | "DAY" | "HOURS" | "MINUTES" | "SECONDS" | "TIMEZONE" | "TZ" => {
                vec![temporal(name, s0()?)?]
            }
            "SHA384" => vec![text(hexdigest::<sha2::Sha384>(s0()?))],
            "LANGMATCHES" => vec![boolean(sparkles_core::sparql::expr::lang_matches(
                s0()?,
                need(1)?,
            ))],
            "STRLANG" | "STRDT" => {
                let l = if name == "STRLANG" {
                    oxrdf::Literal::new_language_tagged_literal(s0()?, need(1)?)
                        .map_err(|e| e.to_string())?
                } else {
                    oxrdf::Literal::new_typed_literal(
                        s0()?,
                        oxrdf::NamedNode::new(need(1)?).map_err(|e| e.to_string())?,
                    )
                };
                vec![Cell {
                    lex: Cow::Owned(l.value().to_owned()),
                    dt: Dt::of_literal(&l),
                }]
            }
            "REGEX" => {
                let re = sparkles_core::sparql::expr::compile_regex(need(1)?, a(2).unwrap_or(""))
                    .map_err(|_| "invalid REGEX pattern or flags")?;
                vec![boolean(re.is_match(s0()?))]
            }
            "COALESCE" => args
                .iter()
                .find_map(|v| v.first())
                .cloned()
                .map(text)
                .into_iter()
                .collect(),
            "IF" => {
                let index = match s0()? {
                    "true" | "1" => 1,
                    "false" | "0" => 2,
                    _ => return Err("IF needs a boolean condition".into()),
                };
                a(index).map(|s| text(s.to_owned())).into_iter().collect()
            }
            "UCASE" => vec![text(s0()?.to_uppercase())],
            "LCASE" => vec![text(s0()?.to_lowercase())],
            "STRLEN" => vec![int(s0()?.chars().count() as i64)],
            "SUBSTR" => {
                let chars: Vec<char> = s0()?.chars().collect();
                let start = number(need(1)?)?.round() as i64;
                let end = match a(2) {
                    Some(l) => start + number(l)?.round() as i64,
                    None => i64::MAX,
                };
                let out: String = chars
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| {
                        let pos = *k as i64 + 1;
                        pos >= start && pos < end
                    })
                    .map(|(_, c)| *c)
                    .collect();
                vec![text(out)]
            }
            "CONCAT" => vec![text(
                args.iter()
                    .filter_map(|v| v.first().cloned())
                    .collect::<Vec<_>>()
                    .concat(),
            )],
            "REPLACE" => {
                let flags = a(3).unwrap_or("");
                for f in flags.chars() {
                    if !matches!(f, 'i' | 's' | 'm' | 'x' | 'q') {
                        return Err(format!("REPLACE flag {f:?} is not i, s, m, x or q"));
                    }
                }
                let pat = need(1)?;
                let translated = sparkles_core::sparql::expr::translate_xpath_pattern(pat, flags)
                    .ok_or_else(|| format!("REPLACE pattern {pat:?} is invalid"))?;
                let re = regex::RegexBuilder::new(&translated)
                    .build()
                    .map_err(|e| format!("REPLACE pattern: {e}"))?;
                let out = if flags.contains('q') {
                    re.replace_all(s0()?, regex::NoExpand(need(2)?))
                        .into_owned()
                } else {
                    let rep = xpath_replacement(need(2)?)?;
                    re.replace_all(s0()?, rep.as_str()).into_owned()
                };
                vec![text(out)]
            }
            "STRBEFORE" => {
                let s = s0()?;
                vec![text(
                    s.find(need(1)?)
                        .map_or(String::new(), |k| s[..k].to_string()),
                )]
            }
            "STRAFTER" => {
                let (s, t) = (s0()?, need(1)?);
                vec![text(
                    s.find(t)
                        .map_or(String::new(), |k| s[k + t.len()..].to_string()),
                )]
            }
            "CONTAINS" => vec![boolean(s0()?.contains(need(1)?))],
            "STRSTARTS" => vec![boolean(s0()?.starts_with(need(1)?))],
            "STRENDS" => vec![boolean(s0()?.ends_with(need(1)?))],
            "ENCODE_FOR_URI" => {
                let mut out = String::new();
                for b in s0()?.bytes() {
                    if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                        out.push(char::from(b));
                    } else {
                        out.push_str(&format!("%{b:02X}"));
                    }
                }
                vec![text(out)]
            }
            "MD5" => vec![text(hexdigest::<md5::Md5>(s0()?))],
            "SHA1" => vec![text(hexdigest::<sha1::Sha1>(s0()?))],
            "SHA256" => vec![text(hexdigest::<sha2::Sha256>(s0()?))],
            "SHA512" => vec![text(hexdigest::<sha2::Sha512>(s0()?))],
            "ABS" | "CEIL" | "FLOOR" | "ROUND" => {
                let s = s0()?;
                let x = number(s)?;
                let y = match name {
                    "ABS" => x.abs(),
                    "CEIL" => x.ceil(),
                    "FLOOR" => x.floor(),
                    _ => (x + 0.5).floor(),
                };
                vec![num_cell(y, !s.contains(['.', 'e', 'E']))]
            }
            _ => return Err(format!("unknown function <{iri}>")),
        });
    }
    Err(format!("unknown function <{iri}>"))
}

/// An XPath `fn:replace` replacement string (SPARQL's REPLACE) in the regex crate's
/// syntax: `$N` names group N, and `\$` and `\\` are a literal dollar and backslash.
fn xpath_replacement(r: &str) -> Result<String, String> {
    let mut out = String::with_capacity(r.len());
    let mut chars = r.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('$') => out.push_str("$$"),
                Some('\\') => out.push('\\'),
                _ => {
                    return Err(format!(
                        "REPLACE replacement {r:?}: a backslash escapes $ or \\ only"
                    ));
                }
            },
            '$' => {
                let mut n = String::new();
                while let Some(d) = chars.peek().filter(|d| d.is_ascii_digit()) {
                    n.push(*d);
                    chars.next();
                }
                if n.is_empty() {
                    return Err(format!(
                        "REPLACE replacement {r:?}: $ must be followed by a group number"
                    ));
                }
                out.push_str(&format!("${{{n}}}"));
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xpath_replacements() {
        let r = |s| super::xpath_replacement(s);
        assert_eq!(r("$1a").unwrap(), "${1}a");
        assert_eq!(r(r"\$x\\").unwrap(), r"$$x\");
        assert!(r("$x").is_err());
        assert!(r(r"\n").is_err());
        let re = regex::Regex::new("(a)(b)").unwrap();
        assert_eq!(re.replace_all("ab", r("$2$1x").unwrap().as_str()), "bax");
    }

    fn one(iri: &str, args: &[&[&str]]) -> Vec<String> {
        let args: Vec<Vec<String>> = args
            .iter()
            .map(|v| v.iter().map(|s| s.to_string()).collect())
            .collect();
        call(iri, &args)
            .unwrap()
            .into_iter()
            .map(|c| c.lex.into_owned())
            .collect()
    }

    #[test]
    fn temporal_and_term_functions() {
        assert_eq!(SPK_FUNCTIONS.len(), 56);
        assert_eq!(table().len(), 84);
        let f = |k: &str| format!("{SPK}{k}");
        let date = &["2024-02-29T13:04:05.75-05:30"][..];
        for (k, v) in [
            ("YEAR", "2024"),
            ("MONTH", "2"),
            ("DAY", "29"),
            ("HOURS", "13"),
            ("MINUTES", "4"),
            ("SECONDS", "5.75"),
            ("TZ", "-05:30"),
            ("TIMEZONE", "-PT5H30M"),
        ] {
            assert!(lookup(&f(k)).is_some());
            assert_eq!(one(&f(k), &[date]), [v]);
        }
        assert_eq!(one(&f("TZ"), &[&["2020-01-01"]]), [""]);
        assert!(call(&f("TIMEZONE"), &[vec!["2020-01-01".into()]]).is_err());
        assert_eq!(one(&f("REGEX"), &[&["ABC"], &["^ab"], &["i"]]), ["true"]);
        assert_eq!(one(&f("LANGMATCHES"), &[&["en-US"], &["EN"]]), ["true"]);
        assert_eq!(one(&f("BOUND"), &[&[]]), ["false"]);
        assert!(call(&f("YEAR"), &[vec!["12:30:01".into()]]).is_err());
        assert!(call(&f("MINUTES"), &[vec!["2024-03-21".into()]]).is_err());
        let args = [
            Some(oxrdf::Literal::from(5i64).into()),
            Some(oxrdf::Literal::new_simple_literal("5").into()),
        ];
        assert_eq!(
            call_terms(&f("ISNUMERIC"), &args).unwrap(),
            Some(oxrdf::Literal::from(true).into())
        );
        assert_eq!(
            call_terms(&f("SAMETERM"), &args).unwrap(),
            Some(oxrdf::Literal::from(false).into())
        );
        assert_eq!(
            call_terms(&f("DATATYPE"), &args).unwrap(),
            Some(oxrdf::vocab::xsd::INTEGER.into_owned().into())
        );
        assert!(call(&f("STRLANG"), &[vec!["x".into()], vec!["bad tag".into()]]).is_err());
    }

    #[test]
    fn language_functions_match_sparql() {
        use sparkles_core::{sparql, store::Store};

        let store = Store::in_memory(Default::default());
        let sparql_value = |expr: &str| {
            let query = format!("SELECT ({expr} AS ?result) WHERE {{}}");
            let rows = sparql::query(store.snapshot(), &query, &Default::default())
                .unwrap()
                .rows()
                .unwrap();
            assert_eq!(rows.len(), 1);
            rows.row(0).unwrap().values()[0].clone()
        };
        let string = |s: &str| Some(Term::Literal(Literal::new_simple_literal(s)));
        let constructor = format!("{SPK}STRLANGDIR");
        assert_eq!(lookup(&constructor).unwrap().required, 3);
        let mut inputs = vec![
            string("sea"),
            Some(Literal::from(42).into()),
            Some(
                Literal::new_language_tagged_literal("mer", "fr")
                    .unwrap()
                    .into(),
            ),
            Some(NamedNode::new("urn:sea").unwrap().into()),
            None,
        ];
        for (value, lang, dir) in [("sea", "EN", "ltr"), ("بحر", "AR", "rtl")] {
            let result =
                call_terms(&constructor, &[string(value), string(lang), string(dir)]).unwrap();
            assert!(result.is_some());
            assert_eq!(
                result,
                sparql_value(&format!(r#"STRLANGDIR("{value}", "{lang}", "{dir}")"#))
            );
            inputs.push(result);
        }
        for name in ["LANGDIR", "hasLANG", "hasLANGDIR"] {
            let iri = format!("{SPK}{name}");
            assert_eq!(lookup(&iri).unwrap().required, 1);
            for input in &inputs {
                let arg = input
                    .as_ref()
                    .map_or_else(|| "?unbound".into(), Term::to_string);
                let expr = format!("{name}({arg})");
                let result = call_terms(&iri, std::slice::from_ref(input));
                if name == "LANGDIR" && matches!(input, Some(Term::NamedNode(_))) {
                    assert!(result.is_err());
                    assert_eq!(sparql_value(&expr), None);
                } else {
                    assert_eq!(result.unwrap(), sparql_value(&expr), "{expr}");
                }
            }
            let blank = Some(BlankNode::default().into());
            let result = call_terms(&iri, &[blank]);
            if name == "LANGDIR" {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), Some(Literal::from(false).into()));
            }
        }
    }

    #[test]
    fn strlangdir_requires_three_bound_strings_and_a_valid_direction() {
        let iri = format!("{SPK}STRLANGDIR");
        let string = |s: &str| Some(Term::Literal(Literal::new_simple_literal(s)));
        let valid = [string("sea"), string("en"), string("ltr")];
        for index in 0..3 {
            let mut args = valid.clone();
            args[index] = None;
            assert_eq!(call_terms(&iri, &args).unwrap(), None);
            for invalid in [
                Literal::from(42).into(),
                Literal::new_language_tagged_literal("en", "en")
                    .unwrap()
                    .into(),
                NamedNode::new("urn:sea").unwrap().into(),
            ] {
                args[index] = Some(invalid);
                assert!(call_terms(&iri, &args).is_err());
            }
        }
        for (lang, dir) in [("", "ltr"), ("en", "LTR"), ("en", "auto"), ("en", "")] {
            assert!(call_terms(&iri, &[string("sea"), string(lang), string(dir)]).is_err());
        }
    }

    #[test]
    fn run_functions() {
        let (run, other) = (RunContext::new(), RunContext::new());
        let f = |k: &str| format!("{SPK}{k}");
        let site = CallSite {
            term_map: 3,
            call: 1,
        };
        let row = |source, row| CallRow { source, row };
        let string = |s: &str| Some(Term::from(Literal::new_simple_literal(s)));
        let call = |run: &RunContext, k: &str, args: &[Option<Term>], site, at| {
            run.call(&f(k), args, Some("http://e/a/b"), site, at)
        };
        let get = |k: &str, args: &[Option<Term>], at| {
            call(&run, k, args, site, at).unwrap().unwrap().to_string()
        };
        // a space cannot be in an IRI
        assert!(call(&run, "IRI", &[string("c d")], site, row(0, 1)).is_err());
        for (s, iri) in [("http://x/y", "http://x/y"), ("c", "http://e/a/c")] {
            assert_eq!(get("URI", &[string(s)], row(0, 1)), format!("<{iri}>"));
        }
        assert_eq!(call(&run, "IRI", &[None], site, row(0, 1)), Ok(None));
        let number = Some(Term::from(Literal::from(5i64)));
        assert!(call(&run, "IRI", std::slice::from_ref(&number), site, row(0, 1)).is_err());
        assert!(
            run.call(&f("IRI"), &[string("c")], None, site, row(0, 1))
                .is_err()
        );

        // one node per string, row and source, and a node of its own for each bare call
        let named = |s: &str, at| get("BNODE", &[string(s)], at);
        assert_eq!(named("a b", row(0, 1)), named("a b", row(0, 1)));
        let nodes = [
            named("a b", row(0, 1)),
            named("a_20b", row(0, 1)),
            named("a b", row(0, 2)),
            named("a b", row(1, 1)),
            get("BNODE", &[], row(0, 1)),
            get("BNODE", &[], row(0, 2)),
            get("BNODE", &[], row(1, 1)),
        ];
        let distinct: std::collections::BTreeSet<_> = nodes.iter().collect();
        assert_eq!(distinct.len(), nodes.len(), "{nodes:?}");
        for n in &nodes {
            assert!(BlankNode::new(n.strip_prefix("_:").unwrap()).is_ok(), "{n}");
        }
        assert_eq!(call(&run, "BNODE", &[None], site, row(0, 1)), Ok(None));
        assert!(
            call(
                &run,
                "BNODE",
                std::slice::from_ref(&number),
                site,
                row(0, 1)
            )
            .is_err()
        );

        assert_eq!(get("NOW", &[], row(0, 1)), get("NOW", &[], row(4, 9)));
        for k in ["RAND", "UUID", "STRUUID"] {
            let v = get(k, &[], row(0, 1));
            assert_eq!(v, get(k, &[], row(0, 1)), "{k}");
            assert_ne!(v, get(k, &[], row(0, 2)), "{k}");
            let next = CallSite {
                term_map: 3,
                call: 2,
            };
            for (run, site) in [(&run, next), (&other, site)] {
                let w = call(run, k, &[], site, row(0, 1)).unwrap().unwrap();
                assert_ne!(v, w.to_string(), "{k}");
            }
        }
        for r in 0..200 {
            let Some(Term::Literal(l)) = call(&run, "RAND", &[], site, row(0, r)).unwrap() else {
                panic!("RAND is a literal")
            };
            let x: f64 = l.value().parse().unwrap();
            assert!((0.0..1.0).contains(&x), "{x}");
            assert!(sparkles_core::xsd::is_valid(&l), "{l}");
        }
        let id = get("UUID", &[], row(0, 1));
        let shape =
            "^<urn:uuid:[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}>$";
        assert!(regex::Regex::new(shape).unwrap().is_match(&id), "{id}");
        // the lexical interface has no run
        assert!(super::call(&f("NOW"), &[]).is_err());
    }

    #[test]
    fn grel_and_idlab() {
        assert_eq!(one(&g("toUpperCase"), &[&["abc"]]), ["ABC"]);
        assert_eq!(one(&g("string_split"), &[&["a;b"], &[";"]]), ["a", "b"]);
        assert_eq!(
            one(&g("string_substring"), &[&["hello"], &["1"], &["3"]]),
            ["el"]
        );
        assert_eq!(
            one(&g("string_replace"), &[&["a-b-c"], &["-"], &["+"]]),
            ["a+b+c"]
        );
        assert_eq!(one(&g("array_join"), &[&["a", "b"], &[","]]), ["a,b"]);
        assert_eq!(
            one(&g("string_toTitlecase"), &[&["hello WORLD"]]),
            ["Hello World"]
        );
        assert_eq!(one(&g("escape"), &[&["a b"], &["url"]]), ["a%20b"]);
        assert_eq!(one(&i("equal"), &[&["a"], &["a"]]), ["true"]);
        assert_eq!(
            one(&i("trueCondition"), &[&["false"], &["x"]]),
            Vec::<String>::new()
        );
        assert_eq!(one(&i("slugify"), &[&["Hello, World!"]]), ["hello-world"]);
        assert_eq!(
            one(&format!("{SPK}SUBSTR"), &[&["hello"], &["2"], &["3"]]),
            ["ell"]
        );
        assert_eq!(
            one(&format!("{SPK}REPLACE"), &[&["abc"], &["b"], &["X"]]),
            ["aXc"]
        );
        assert_eq!(one(&format!("{SPK}ROUND"), &[&["2.5"]]), ["3.0E0"]);
        assert_eq!(one(&format!("{SPK}ABS"), &[&["-2"]]), ["2"]);
        assert!(lookup(&g("toUpperCase")).is_some());
        assert!(lookup("http://ex.org/nope").is_none());
    }

    #[test]
    fn replace_xpath_dot_x_q_and_diagnostics() {
        let rep = format!("{SPK}REPLACE");
        // Without `s`, `.` excludes `\r` and `\n`; with `s`, it matches both.
        assert_eq!(one(&rep, &[&["a\rb\nc"], &["."], &["X"]]), ["X\rX\nX"]);
        assert_eq!(
            one(&rep, &[&["a\rb\nc"], &["."], &["X"], &["s"]]),
            ["XXXXX"]
        );
        // XPath `x` preserves literal space in `[ ]` while still excluding `\r` from `.`.
        assert_eq!(
            one(&rep, &[&[" axb a\rb"], &["[ ] a . b"], &["Y"], &["x"]]),
            ["Y a\rb"]
        );
        // `q` treats both pattern and replacement literally (`$` and `\` are ordinary).
        assert_eq!(one(&rep, &[&["a.b"], &["."], &["$"], &["q"]]), ["a$b"]);
        assert_eq!(
            one(&rep, &[&["a.b"], &["."], &[r"\$1\"], &["q"]]),
            [r"a\$1\b"]
        );
        // Underlying regex compiler diagnostic is preserved.
        let err = call(
            &rep,
            &[vec!["a".into()], vec!["[".into()], vec!["x".into()]],
        )
        .unwrap_err();
        assert!(err.contains("REPLACE pattern:"), "{err}");
        assert!(err.contains("unclosed"), "{err}");
        // Preserves the regex crate's default 10 MiB NFA limit above expr::compile_regex's 4 MiB.
        let big = [150usize, 200, 250, 300, 400, 500]
            .into_iter()
            .map(|n| format!(r"\w{{{n}}}"))
            .find(|pat| sparkles_core::sparql::expr::compile_regex(pat, "").is_err())
            .expect("large repetition exceeds 4 MiB query helper limit");
        assert_eq!(one(&rep, &[&["a"], &[big.as_str()], &["X"]]), ["a"]);
    }
}
