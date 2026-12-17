//! The lexical spaces and facet spaces of the OWL 2 datatype map (structural
//! specification §4), which the OWL 2 DL check applies to literals (§5.7), to datatype
//! restrictions (§7.5) and to the datatypes that datatype definitions introduce (§9.4).
//!
//! The lexical spaces are those of XML Schema 1.1 Part 2 for the `xsd:` datatypes, of
//! the `rdf:PlainLiteral` specification and of §4.1 for `owl:real` and `owl:rational`.
//! A lexical form is checked as it is, so a form with surrounding whitespace is outside
//! the lexical space of a numeric datatype, as RDF 1.1 Concepts reads XML Schema.
//!
//! ```
//! use sparkles_owl::datatypes::lexical;
//! let xsd = |l: &str| format!("http://www.w3.org/2001/XMLSchema#{l}");
//! assert_eq!(lexical(&xsd("integer"), "-12"), Some(true));
//! assert_eq!(lexical(&xsd("byte"), "300"), Some(false));
//! assert_eq!(lexical("http://ex.org/dt", "x"), None);
//! ```

use crate::model::*;
use crate::vocab;
use sparkles_ontology::xml_literal;
pub use sparkles_ontology::xml_literal::{
    XML_CANONICAL_GROWTH, XML_CANONICAL_SLACK, xml_canonical_cap, xml_literal_value,
};
pub(crate) use sparkles_ontology::xml_literal::{is_name_char, name, xml_chars, xml_value_scratch};
#[cfg(test)]
use sparkles_ontology::xml_literal::{xml_canonical, xml_content, xml_namespace_value};
use std::str::FromStr;

const XSD: &str = vocab::XSD;

fn local(datatype: &str) -> Option<&str> {
    datatype.strip_prefix(XSD)
}

/// Whether `lex` is in the lexical space of `datatype`: `None` for a datatype outside
/// the OWL 2 datatype map, whose lexical space is not known, and for `rdfs:Literal`.
pub fn lexical(datatype: &str, lex: &str) -> Option<bool> {
    if datatype == vocab::OWL_REAL {
        // §4.1: owl:real provides no lexical forms
        return Some(false);
    }
    if datatype == vocab::OWL_RATIONAL {
        return Some(rational(lex));
    }
    if datatype == vocab::RDF_PLAIN_LITERAL {
        return Some(plain_literal(lex));
    }
    if datatype == vocab::RDF_LANG_STRING {
        return Some(xml_chars(lex));
    }
    if datatype == vocab::RDF_XML_LITERAL {
        // RDF Concepts 2004 §5.1: only exclusive canonical content (item 1743)
        return Some(xml_literal::lexical(lex));
    }
    let l = local(datatype)?;
    Some(match l {
        "string" => xml_chars(lex),
        "normalizedString" => normalized(lex),
        "token" => token(lex),
        "language" => language_tag(lex),
        "Name" => name(lex, true),
        "NCName" => name(lex, false),
        "NMTOKEN" => !lex.is_empty() && lex.chars().all(is_name_char),
        "boolean" => matches!(lex, "true" | "false" | "1" | "0"),
        "decimal" => decimal(lex),
        "integer" | "nonNegativeInteger" | "nonPositiveInteger" | "positiveInteger"
        | "negativeInteger" | "long" | "int" | "short" | "byte" | "unsignedLong"
        | "unsignedInt" | "unsignedShort" | "unsignedByte" => integer_in(l, lex),
        "double" | "float" => floating(lex),
        "hexBinary" => lex.len().is_multiple_of(2) && lex.bytes().all(|b| b.is_ascii_hexdigit()),
        "base64Binary" => base64(lex),
        // XML Schema 1.1: every finite sequence of characters is an anyURI lexical form
        "anyURI" => xml_chars(lex),
        "dateTime" => oxsdatatypes::DateTime::from_str(lex).is_ok(),
        "dateTimeStamp" => {
            oxsdatatypes::DateTime::from_str(lex).is_ok_and(|d| d.timezone_offset().is_some())
        }
        _ => return None,
    })
}

/// An upper bound on the heap bytes that [`lexical`] holds at once while it checks `lex`
/// against `datatype`, found without allocating. Only the base64 and XML literal checks
/// allocate, and every other datatype's check holds nothing. An XML literal's bound also
/// covers [`xml_literal_value`], which the classifiers call for its value.
pub(crate) fn lexical_scratch(datatype: &str, lex: &str) -> usize {
    if datatype == vocab::RDF_XML_LITERAL {
        return xml_value_scratch(lex);
    }
    0
}

/// The constraining facets of `datatype` that OWL 2 supports (§4.1 to §4.8): `None`
/// for a datatype outside the OWL 2 datatype map, and an empty list for `xsd:boolean`,
/// `rdf:XMLLiteral` and `rdfs:Literal`, which have none.
pub fn facets(datatype: &str) -> Option<&'static [&'static str]> {
    const ORDER: &[&str] = &[
        "http://www.w3.org/2001/XMLSchema#minInclusive",
        "http://www.w3.org/2001/XMLSchema#maxInclusive",
        "http://www.w3.org/2001/XMLSchema#minExclusive",
        "http://www.w3.org/2001/XMLSchema#maxExclusive",
    ];
    const STRING: &[&str] = &[
        "http://www.w3.org/2001/XMLSchema#length",
        "http://www.w3.org/2001/XMLSchema#minLength",
        "http://www.w3.org/2001/XMLSchema#maxLength",
        "http://www.w3.org/2001/XMLSchema#pattern",
    ];
    const PLAIN: &[&str] = &[
        "http://www.w3.org/2001/XMLSchema#length",
        "http://www.w3.org/2001/XMLSchema#minLength",
        "http://www.w3.org/2001/XMLSchema#maxLength",
        "http://www.w3.org/2001/XMLSchema#pattern",
        "http://www.w3.org/1999/02/22-rdf-syntax-ns#langRange",
    ];
    const BINARY: &[&str] = &[
        "http://www.w3.org/2001/XMLSchema#length",
        "http://www.w3.org/2001/XMLSchema#minLength",
        "http://www.w3.org/2001/XMLSchema#maxLength",
    ];
    if datatype == vocab::OWL_REAL || datatype == vocab::OWL_RATIONAL {
        return Some(ORDER);
    }
    if datatype == vocab::RDF_PLAIN_LITERAL || datatype == vocab::RDF_LANG_STRING {
        return Some(PLAIN);
    }
    if datatype == vocab::RDF_XML_LITERAL || datatype == vocab::RDFS_LITERAL {
        return Some(&[]);
    }
    Some(match local(datatype)? {
        "decimal" | "integer" | "nonNegativeInteger" | "nonPositiveInteger" | "positiveInteger"
        | "negativeInteger" | "long" | "int" | "short" | "byte" | "unsignedLong"
        | "unsignedInt" | "unsignedShort" | "unsignedByte" | "double" | "float" | "dateTime"
        | "dateTimeStamp" => ORDER,
        "string" | "normalizedString" | "token" | "language" | "Name" | "NCName" | "NMTOKEN"
        | "anyURI" => STRING,
        "hexBinary" | "base64Binary" => BINARY,
        "boolean" => &[],
        _ => return None,
    })
}

/// Whether `datatype` is a numeric datatype whose value space is in that of `owl:real`.
fn is_real(datatype: &str) -> bool {
    datatype == vocab::OWL_REAL
        || datatype == vocab::OWL_RATIONAL
        || local(datatype).is_some_and(|l| l == "decimal" || integer_bounds(l).is_some())
}

/// Why the constraining value `value` of `facet` is outside the facet space of
/// `datatype` (§7.5), or `None` when the pair is in it. The facet must be one that
/// `datatype` supports, and the value a literal of the datatype the facet ranges over:
/// a number of `owl:real` for the order facets of the numeric datatypes, a value of
/// the datatype itself for the order facets of `xsd:double`, `xsd:float` and the time
/// instants, a nonnegative integer for the length facets, and a string for
/// `xsd:pattern` and `rdf:langRange`. A value whose lexical form is outside its own
/// datatype is reported as a literal, not here.
pub fn facet_problem(datatype: &str, facet: &str, value: &Literal) -> Option<String> {
    let supported = facets(datatype)?;
    if !supported.contains(&facet) {
        return Some(if supported.is_empty() {
            format!(
                "the datatype <{datatype}> supports no constraining facets, so <{facet}> cannot restrict it"
            )
        } else {
            format!("the constraining facet <{facet}> does not apply to the datatype <{datatype}>")
        });
    }
    let vt = value.datatype();
    let facet_local = facet.rsplit(['#', '/']).next().unwrap_or(facet);
    let ok = match facet_local {
        "minInclusive" | "maxInclusive" | "minExclusive" | "maxExclusive" => {
            if is_real(datatype) {
                is_real(vt) && vt != vocab::OWL_REAL
            } else if datatype.ends_with("#dateTime") || datatype.ends_with("#dateTimeStamp") {
                let stamp = datatype.ends_with("#dateTimeStamp");
                (vt.ends_with("#dateTime") || vt.ends_with("#dateTimeStamp"))
                    && local(vt).is_some()
                    && (!stamp
                        || oxsdatatypes::DateTime::from_str(value.value())
                            .is_ok_and(|d| d.timezone_offset().is_some()))
            } else {
                vt == datatype
            }
        }
        "length" | "minLength" | "maxLength" => nonnegative_integer(vt, value.value()),
        "pattern" => string_value(vt, value.value()).is_some_and(pattern),
        "langRange" => string_value(vt, value.value()).is_some_and(language_range),
        _ => true,
    };
    (!ok).then(|| {
        format!(
            "the value {} of <{facet}> is outside the facet space of <{datatype}>",
            crate::ofn::Renderer::new(Vec::<(String, String)>::new()).literal(value)
        )
    })
}

/// Whether the literal `lex`^^`datatype` is a nonnegative integer: a value of an
/// integer datatype, an `xsd:decimal` without a fractional part or an `owl:rational`
/// whose denominator divides its numerator (§4.1 nests these value spaces in
/// `owl:real`).
fn nonnegative_integer(datatype: &str, lex: &str) -> bool {
    if !is_real(datatype) || lexical(datatype, lex) != Some(true) {
        return false;
    }
    // a sign is a minus only on a zero
    let unsigned = |s: &str| {
        s.strip_prefix('-')
            .is_none_or(|d| d.bytes().all(|b| b == b'0' || b == b'.'))
    };
    if datatype == vocab::OWL_RATIONAL {
        let Some((n, d)) = lex.split_once('/') else {
            return false;
        };
        let digits = |s: &str| s.trim_start_matches(['+', '-']).as_bytes().to_vec();
        return divides(&digits(d), &digits(n)) && unsigned(n);
    }
    match local(datatype) {
        Some("decimal") => {
            let (whole, frac) = lex.split_once('.').unwrap_or((lex, ""));
            frac.bytes().all(|b| b == b'0') && unsigned(whole)
        }
        Some(l) if integer_bounds(l).is_some() => unsigned(lex),
        _ => false,
    }
}

/// The string that the literal `lex`^^`datatype` denotes, when its value is a string:
/// a literal of `xsd:string` or a datatype derived from it, or an `rdf:PlainLiteral`
/// without a language tag.
fn string_value<'a>(datatype: &str, lex: &'a str) -> Option<&'a str> {
    let text = if datatype == vocab::RDF_PLAIN_LITERAL {
        lex.strip_suffix('@')?
    } else if matches!(
        local(datatype)?,
        "string" | "normalizedString" | "token" | "language" | "Name" | "NCName" | "NMTOKEN"
    ) {
        lex
    } else {
        return None;
    };
    (lexical(datatype, lex) == Some(true)).then_some(text)
}

/// Whether the decimal digits `d`, not all zero, divide the decimal digits `n`, of any
/// length, by schoolbook long division.
fn divides(d: &[u8], n: &[u8]) -> bool {
    let trim = |x: &[u8]| -> Vec<u8> {
        let start = x.iter().position(|&b| b != b'0').unwrap_or(x.len());
        x[start..].to_vec()
    };
    let d = trim(d);
    if d.is_empty() {
        return false;
    }
    // `a >= b` for digit strings without leading zeros
    let ge = |a: &[u8], b: &[u8]| a.len() > b.len() || a.len() == b.len() && a >= b;
    let mut rem: Vec<u8> = Vec::with_capacity(d.len() + 1);
    for &digit in n {
        rem.push(digit);
        rem = trim(&rem);
        while ge(&rem, &d) {
            // rem -= d
            let mut borrow = 0i8;
            let offset = rem.len() - d.len();
            for i in (0..rem.len()).rev() {
                let sub = if i >= offset {
                    (d[i - offset] - b'0') as i8
                } else {
                    0
                };
                let mut v = (rem[i] - b'0') as i8 - sub - borrow;
                borrow = i8::from(v < 0);
                if v < 0 {
                    v += 10;
                }
                rem[i] = b'0' + v as u8;
            }
            rem = trim(&rem);
        }
    }
    rem.is_empty()
}

/// How deeply groups and subtracted character classes may nest in a pattern the check
/// accepts, which bounds the recognizer's recursion. A deeper pattern is refused, as
/// common regular expression engines refuse it.
const PATTERN_NESTING: usize = 250;

/// Whether `p` is a regular expression of XML Schema 1.1 Part 2, Appendix G, nested at
/// most [`PATTERN_NESTING`] deep.
fn pattern(p: &str) -> bool {
    let mut r = Regex {
        c: p.chars().collect(),
        i: 0,
        depth: 0,
    };
    r.reg_exp() && r.i == r.c.len()
}

/// A recursive-descent recognizer of the XML Schema regular expression grammar.
struct Regex {
    c: Vec<char>,
    i: usize,
    depth: usize,
}

impl Regex {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let hit = self.peek() == Some(c);
        self.i += usize::from(hit);
        hit
    }

    /// `regExp ::= branch ( '|' branch )*`
    fn reg_exp(&mut self) -> bool {
        loop {
            if !self.branch() {
                return false;
            }
            if !self.eat('|') {
                return true;
            }
        }
    }

    /// `branch ::= piece*`
    fn branch(&mut self) -> bool {
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                return true;
            }
            if !self.atom() || !self.quantifier() {
                return false;
            }
        }
        true
    }

    /// `quantifier ::= [?*+] | '{' quantity '}'`, optional
    fn quantifier(&mut self) -> bool {
        if self.eat('?') || self.eat('*') || self.eat('+') {
            return true;
        }
        if !self.eat('{') {
            return true;
        }
        let Some(min) = self.number() else {
            return false;
        };
        if self.eat(',')
            && let Some(max) = self.number()
            && max < min
        {
            return false;
        }
        self.eat('}')
    }

    /// The digits of a quantity without leading zeros, which compare as numbers of any
    /// size by their length and then their text.
    fn number(&mut self) -> Option<(usize, String)> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        let digits: String = self.c[start..self.i].iter().collect();
        if digits.is_empty() {
            return None;
        }
        let trimmed = digits.trim_start_matches('0').to_string();
        Some((trimmed.len(), trimmed))
    }

    /// Run `f` one level deeper, refusing a pattern nested past [`PATTERN_NESTING`].
    fn nested(&mut self, f: impl FnOnce(&mut Self) -> bool) -> bool {
        if self.depth >= PATTERN_NESTING {
            return false;
        }
        self.depth += 1;
        let ok = f(self);
        self.depth -= 1;
        ok
    }

    /// `atom ::= NormalChar | charClass | '(' regExp ')'`
    fn atom(&mut self) -> bool {
        match self.peek() {
            Some('(') => {
                self.i += 1;
                self.nested(|r| r.reg_exp() && r.eat(')'))
            }
            Some('[') => self.char_class_expr(),
            Some('\\') => self.escape().is_some(),
            Some('.') => {
                self.i += 1;
                true
            }
            Some('?' | '*' | '+' | '{' | '}' | ')' | ']' | '|') | None => false,
            Some(_) => {
                self.i += 1;
                true
            }
        }
    }

    /// An escape after its backslash's position: `Some(Some(c))` for a single-character
    /// escape of `c`, `Some(None)` for a multi-character or category escape.
    fn escape(&mut self) -> Option<Option<char>> {
        self.i += 1;
        let c = self.peek()?;
        self.i += 1;
        match c {
            'n' => Some(Some('\n')),
            'r' => Some(Some('\r')),
            't' => Some(Some('\t')),
            '\\' | '|' | '.' | '?' | '*' | '+' | '(' | ')' | '{' | '}' | '-' | '[' | ']' | '^' => {
                Some(Some(c))
            }
            's' | 'S' | 'i' | 'I' | 'c' | 'C' | 'd' | 'D' | 'w' | 'W' => Some(None),
            'p' | 'P' => {
                if !self.eat('{') {
                    return None;
                }
                let start = self.i;
                while self.peek().is_some_and(|c| c != '}') {
                    self.i += 1;
                }
                let prop: String = self.c[start..self.i].iter().collect();
                if !self.eat('}') {
                    return None;
                }
                char_prop(&prop).then_some(None)
            }
            _ => None,
        }
    }

    /// `charClassExpr ::= '[' charGroup ']'`, with
    /// `charGroup ::= ( posCharGroup | negCharGroup ) ( '-' charClassExpr )?`
    fn char_class_expr(&mut self) -> bool {
        if !self.eat('[') {
            return false;
        }
        self.eat('^');
        let mut parts = 0;
        loop {
            match self.peek() {
                None => return false,
                Some(']') => {
                    self.i += 1;
                    return parts > 0;
                }
                Some('-') if self.c.get(self.i + 1) == Some(&'[') => {
                    self.i += 1;
                    return parts > 0 && self.nested(|r| r.char_class_expr()) && self.eat(']');
                }
                Some('[') => return false,
                Some(_) => {
                    let Some(start) = self.single_or_class() else {
                        return false;
                    };
                    parts += 1;
                    // a range, unless the hyphen ends the group or starts a subtraction,
                    // or is a literal hyphen before a subtraction (G.4.1)
                    let next = |n: usize| self.c.get(self.i + n).copied();
                    let before_subtraction = next(1) == Some('-') && next(2) == Some('[');
                    if self.peek() == Some('-')
                        && !matches!(next(1), Some(']' | '[') | None)
                        && !before_subtraction
                    {
                        self.i += 1;
                        let (Some(lo), Some(Some(hi))) = (start, self.single_or_class()) else {
                            return false;
                        };
                        if hi < lo {
                            return false;
                        }
                    }
                }
            }
        }
    }

    /// One part of a group: `Some(Some(c))` for a single character, `Some(None)` for
    /// an escape that stands for several.
    fn single_or_class(&mut self) -> Option<Option<char>> {
        match self.peek()? {
            '\\' => self.escape(),
            '[' | ']' => None,
            c => {
                self.i += 1;
                Some(Some(c))
            }
        }
    }
}

/// `charProp ::= IsCategory | IsBlock`
fn char_prop(p: &str) -> bool {
    const CATEGORIES: [&str; 36] = [
        "L", "Lu", "Ll", "Lt", "Lm", "Lo", "M", "Mn", "Mc", "Me", "N", "Nd", "Nl", "No", "P", "Pc",
        "Pd", "Ps", "Pe", "Pi", "Pf", "Po", "Z", "Zs", "Zl", "Zp", "S", "Sm", "Sc", "Sk", "So",
        "C", "Cc", "Cf", "Co", "Cn",
    ];
    CATEGORIES.contains(&p)
        || p.strip_prefix("Is").is_some_and(|b| {
            !b.is_empty() && b.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Whether `r` is a language range of RFC 4647, in the extended form that contains the
/// basic one: `*` or up to eight letters, then subtags of up to eight letters and
/// digits or `*`, each after a hyphen.
fn language_range(r: &str) -> bool {
    let mut subtags = r.split('-');
    let first = subtags.next().unwrap_or("");
    let tag = |s: &str, alnum: bool| {
        s == "*"
            || (1..=8).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphabetic() || alnum && b.is_ascii_digit())
    };
    tag(first, false) && subtags.all(|s| tag(s, true))
}

// ------------------------------------------------------------- lexical forms ------

pub(crate) fn normalized(s: &str) -> bool {
    xml_chars(s) && !s.contains(['\r', '\n', '\t'])
}

pub(crate) fn token(s: &str) -> bool {
    normalized(s) && !s.starts_with(' ') && !s.ends_with(' ') && !s.contains("  ")
}

/// The pattern of `xsd:language`: `[a-zA-Z]{1,8}(-[a-zA-Z0-9]{1,8})*`.
pub(crate) fn language_tag(s: &str) -> bool {
    let mut parts = s.split('-');
    let first = parts.next().unwrap_or("");
    (1..=8).contains(&first.len())
        && first.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn unsigned_part(s: &str) -> &str {
    s.strip_prefix(['+', '-']).unwrap_or(s)
}

/// `(\+|-)?([0-9]+(\.[0-9]*)?|\.[0-9]+)`
fn decimal(s: &str) -> bool {
    let d = unsigned_part(s);
    match d.split_once('.') {
        None => digits(d),
        Some((i, f)) => (digits(i) && (f.is_empty() || digits(f))) || (i.is_empty() && digits(f)),
    }
}

/// The value range of an integer datatype, by local name; `None` bounds are unbounded.
fn integer_bounds(l: &str) -> Option<(Option<i128>, Option<i128>)> {
    Some(match l {
        "integer" => (None, None),
        "nonNegativeInteger" => (Some(0), None),
        "nonPositiveInteger" => (None, Some(0)),
        "positiveInteger" => (Some(1), None),
        "negativeInteger" => (None, Some(-1)),
        "long" => (Some(i64::MIN as i128), Some(i64::MAX as i128)),
        "int" => (Some(i32::MIN as i128), Some(i32::MAX as i128)),
        "short" => (Some(i16::MIN as i128), Some(i16::MAX as i128)),
        "byte" => (Some(i8::MIN as i128), Some(i8::MAX as i128)),
        "unsignedLong" => (Some(0), Some(u64::MAX as i128)),
        "unsignedInt" => (Some(0), Some(u32::MAX as i128)),
        "unsignedShort" => (Some(0), Some(u16::MAX as i128)),
        "unsignedByte" => (Some(0), Some(u8::MAX as i128)),
        _ => return None,
    })
}

/// `(\+|-)?[0-9]+` within the range of the integer datatype `l`.
fn integer_in(l: &str, s: &str) -> bool {
    let Some((min, max)) = integer_bounds(l) else {
        return false;
    };
    if !digits(unsigned_part(s)) {
        return false;
    }
    let negative = s.starts_with('-');
    let magnitude = unsigned_part(s).trim_start_matches('0');
    match magnitude.parse::<i128>() {
        Ok(m) => {
            let v = if negative { -m } else { m };
            min.is_none_or(|x| v >= x) && max.is_none_or(|x| v <= x)
        }
        // "0…0" parses as empty: zero
        Err(_) if magnitude.is_empty() => min.is_none_or(|x| x <= 0) && max.is_none_or(|x| x >= 0),
        // beyond i128: only an unbounded side takes it
        Err(_) => {
            if negative {
                min.is_none()
            } else {
                max.is_none()
            }
        }
    }
}

/// `(\+|-)?([0-9]+(\.[0-9]*)?|\.[0-9]+)([Ee](\+|-)?[0-9]+)?|(\+|-)?INF|NaN`
fn floating(s: &str) -> bool {
    if matches!(s, "INF" | "+INF" | "-INF" | "NaN") {
        return true;
    }
    let (mantissa, exponent) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    decimal(mantissa) && exponent.is_none_or(|e| digits(unsigned_part(e)))
}

/// `owl:rational` (§4.1): an integer numerator, `/`, and a positive integer
/// denominator without a sign.
fn rational(s: &str) -> bool {
    let Some((n, d)) = s.split_once('/') else {
        return false;
    };
    digits(unsigned_part(n)) && digits(d) && d.bytes().any(|b| b != b'0')
}

/// `rdf:PlainLiteral`: a string, `@`, and an empty or well-formed language tag.
fn plain_literal(s: &str) -> bool {
    let Some((text, lang)) = s.rsplit_once('@') else {
        return false;
    };
    xml_chars(text) && (lang.is_empty() || language_tag(lang))
}

/// The base64 grammar of XML Schema 1.1: groups of four characters of the alphabet,
/// the last possibly padded with `=`, with single spaces allowed between characters.
fn base64(s: &str) -> bool {
    if s.starts_with(' ') || s.ends_with(' ') || s.contains("  ") {
        return false;
    }
    // the characters without their spaces, read in place
    let cs = || s.bytes().filter(|b| *b != b' ');
    let n = cs().count();
    if !n.is_multiple_of(4) {
        return false;
    }
    let alpha = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    let pad = cs().rev().take_while(|b| *b == b'=').count();
    if pad > 2 || !cs().take(n - pad).all(alpha) {
        return false;
    }
    // the character before the padding carries no bits the padding drops
    if pad == 0 {
        return true;
    }
    match (pad, cs().rev().nth(pad)) {
        (1, Some(b)) => b"AEIMQUYcgkosw048".contains(&b),
        (2, Some(b)) => b"AQgw".contains(&b),
        _ => true,
    }
}

/// Why an `xsd:dateTime` lexical form has no fields that [`date_time_parts`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateTimeError {
    /// the form is outside the lexical space
    IllTyped,
    /// the year is beyond fifteen digits, which the fields do not hold
    Large,
}

/// The fields of an `xsd:dateTime` lexical form of XML Schema 1.1 §3.3.7, read exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTimeParts<'a> {
    /// the year with astronomical numbering, so that year 0 is 1 BCE
    pub year: i64,
    pub month: u8,
    pub day: u8,
    /// the hour, which is 24 only at `24:00:00`
    pub hour: u8,
    pub minute: u8,
    /// the seconds as written, `ss` or `ss.s+`, with every digit of the fraction
    pub seconds: &'a str,
    /// the timezone offset in minutes, when the form has one
    pub offset: Option<i16>,
}

fn two(s: &str) -> Option<i64> {
    (s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The days from 1970-01-01 to a date of the proleptic Gregorian calendar, with
/// astronomical year numbering, so that year 0 is 1 BCE as in XML Schema 1.1.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i128 {
    let y = i128::from(if m <= 2 { y - 1 } else { y });
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i128::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i128::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The date of the proleptic Gregorian calendar that lies `days` after 1970-01-01, as
/// its year, month and day, the inverse of [`days_from_civil`].
pub fn civil_from_days(days: i128) -> (i128, u8, u8) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let y = yoe + era * 400 + i128::from(m <= 2);
    (y, m, d)
}

/// The fields of an `xsd:dateTime` lexical form of XML Schema 1.1 §3.3.7,
/// `-?yyyy-mm-ddThh:mm:ss(.s+)?(Z|(+|-)hh:mm)?`, with years of up to fifteen digits and
/// seconds of any precision. Unlike [`lexical`], which reads date-times with a parser
/// that refuses fractions of a second past eighteen digits, this reads every form of the
/// lexical space whose year fits, and keeps the fraction as written.
pub fn date_time_parts(lex: &str) -> Result<DateTimeParts<'_>, DateTimeError> {
    let bad = DateTimeError::IllTyped;
    // every form is ASCII, which also keeps the slices below on character boundaries
    if !lex.is_ascii() {
        return Err(bad);
    }
    let (neg, s) = match lex.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, lex),
    };
    let (date, rest) = s.split_once('T').ok_or(bad)?;
    let mut dp = date.splitn(3, '-');
    let ys = dp.next().ok_or(bad)?;
    let month = dp.next().and_then(two).ok_or(bad)?;
    let day = dp.next().and_then(two).ok_or(bad)?;
    if ys.len() < 4
        || !ys.bytes().all(|b| b.is_ascii_digit())
        || (ys.len() > 4 && ys.starts_with('0'))
    {
        return Err(bad);
    }
    if ys.len() > 15 {
        return Err(DateTimeError::Large);
    }
    let year: i64 = ys.parse().map_err(|_| DateTimeError::Large)?;
    let year = if neg { -year } else { year };
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return Err(bad);
    }
    let (time, offset) = if let Some(t) = rest.strip_suffix('Z') {
        (t, Some(0i16))
    } else if rest.len() > 6 && matches!(rest.as_bytes()[rest.len() - 6], b'+' | b'-') {
        let (t, o) = rest.split_at(rest.len() - 6);
        let sign = if o.starts_with('-') { -1 } else { 1 };
        let h = two(&o[1..3]).ok_or(bad)?;
        let m = two(&o[4..6]).ok_or(bad)?;
        if &o[3..4] != ":" || m > 59 || h > 14 || (h == 14 && m != 0) {
            return Err(bad);
        }
        (t, Some(sign * (h * 60 + m) as i16))
    } else {
        (rest, None)
    };
    let mut tp = time.splitn(3, ':');
    let (Some(hs), Some(ms), Some(ss)) = (tp.next(), tp.next(), tp.next()) else {
        return Err(bad);
    };
    let h = two(hs).ok_or(bad)?;
    let mi = two(ms).ok_or(bad)?;
    let (whole, frac) = ss.split_once('.').unwrap_or((ss, ""));
    let sec_whole = two(whole).ok_or(bad)?;
    if ss.contains('.') && (frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit())) {
        return Err(bad);
    }
    let zero_frac = frac.bytes().all(|b| b == b'0');
    if mi > 59 || sec_whole > 59 || h > 24 || (h == 24 && (mi != 0 || sec_whole != 0 || !zero_frac))
    {
        return Err(bad);
    }
    Ok(DateTimeParts {
        year,
        month: month as u8,
        day: day as u8,
        hour: h as u8,
        minute: mi as u8,
        seconds: ss,
        offset,
    })
}

// ------------------------------------------------------------ the literals ------

/// Every literal of an axiom with whether it is the value of an annotation, and every
/// datatype restriction of its data ranges.
pub(crate) struct Literals<'a> {
    pub literals: Vec<(&'a Literal, bool)>,
    pub restrictions: Vec<(&'a Datatype, &'a FacetRestriction)>,
}

impl<'a> Literals<'a> {
    pub(crate) fn of<E>(
        ax: &'a Axiom,
        step: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Self, E> {
        let mut out = Literals {
            literals: Vec::new(),
            restrictions: Vec::new(),
        };
        out.kind(&ax.kind, step)?;
        for a in &ax.annotations {
            out.annotation(a, step)?;
        }
        Ok(out)
    }

    pub(crate) fn of_annotations<E>(
        annotations: impl IntoIterator<Item = &'a Annotation>,
        step: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Self, E> {
        let mut out = Literals {
            literals: Vec::new(),
            restrictions: Vec::new(),
        };
        for a in annotations {
            out.annotation(a, step)?;
        }
        Ok(out)
    }

    fn annotation<E>(
        &mut self,
        a: &'a Annotation,
        step: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        step()?;
        if let AnnotationValue::Literal(l) = &a.value {
            self.literals.push((l, true));
        }
        for x in &a.annotations {
            self.annotation(x, step)?;
        }
        Ok(())
    }

    fn range<E>(
        &mut self,
        r: &'a DataRange,
        step: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        step()?;
        match r {
            DataRange::Datatype(_) => {}
            DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
                for r in rs {
                    self.range(r, step)?;
                }
            }
            DataRange::ComplementOf(r) => self.range(r, step)?,
            DataRange::OneOf(ls) => {
                for l in ls {
                    step()?;
                    self.literals.push((l, false));
                }
            }
            DataRange::DatatypeRestriction(d, fs) => {
                for f in fs {
                    step()?;
                    self.literals.push((&f.value, false));
                    self.restrictions.push((d, f));
                }
            }
        }
        Ok(())
    }

    fn class<E>(
        &mut self,
        c: &'a ClassExpression,
        step: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        step()?;
        use ClassExpression as C;
        match c {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for c in cs {
                    self.class(c, step)?;
                }
            }
            C::ObjectComplementOf(c)
            | C::ObjectSomeValuesFrom(_, c)
            | C::ObjectAllValuesFrom(_, c) => self.class(c, step)?,
            C::ObjectMinCardinality(_, _, Some(c))
            | C::ObjectMaxCardinality(_, _, Some(c))
            | C::ObjectExactCardinality(_, _, Some(c)) => self.class(c, step)?,
            C::DataSomeValuesFrom(_, r) | C::DataAllValuesFrom(_, r) => self.range(r, step)?,
            C::DataMinCardinality(_, _, Some(r))
            | C::DataMaxCardinality(_, _, Some(r))
            | C::DataExactCardinality(_, _, Some(r)) => self.range(r, step)?,
            C::DataHasValue(_, l) => self.literals.push((l, false)),
            _ => {}
        }
        Ok(())
    }

    fn kind<E>(
        &mut self,
        k: &'a AxiomKind,
        step: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        step()?;
        use AxiomKind as K;
        match k {
            K::SubClassOf(a, b) => {
                self.class(a, step)?;
                self.class(b, step)?;
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    self.class(c, step)?;
                }
            }
            K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
                for c in cs {
                    self.class(c, step)?;
                }
            }
            K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::HasKey(c, _, _) => self.class(c, step)?,
            K::ClassAssertion(c, _) => self.class(c, step)?,
            K::DataPropertyRange(_, r) | K::DatatypeDefinition(_, r) => self.range(r, step)?,
            K::DataPropertyAssertion(_, _, l) | K::NegativeDataPropertyAssertion(_, _, l) => {
                self.literals.push((l, false))
            }
            K::AnnotationAssertion(_, _, AnnotationValue::Literal(l)) => {
                self.literals.push((l, true))
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    fn xsd(l: &str) -> String {
        format!("{XSD}{l}")
    }

    #[test]
    fn numbers() {
        for (dt, ok, bad) in [
            (
                "integer",
                &[
                    "0",
                    "-12",
                    "+7",
                    "0012",
                    "123456789012345678901234567890123456789012",
                ][..],
                &["", "1.0", " 1", "1 ", "+", "1e3", "٣"][..],
            ),
            ("nonNegativeInteger", &["0", "-0", "+5"], &["-1"]),
            ("nonPositiveInteger", &["0", "-0", "-5", "+0"], &["1"]),
            ("positiveInteger", &["1", "+0001"], &["0", "-0", "-1"]),
            ("negativeInteger", &["-1"], &["0", "-0", "1"]),
            ("byte", &["-128", "127"], &["128", "-129"]),
            ("unsignedByte", &["255", "0"], &["256", "-1"]),
            ("short", &["-32768", "32767"], &["32768"]),
            ("int", &["2147483647"], &["2147483648"]),
            ("long", &["-9223372036854775808"], &["9223372036854775808"]),
            (
                "unsignedLong",
                &["18446744073709551615"],
                &["18446744073709551616"],
            ),
            ("unsignedInt", &["4294967295"], &["4294967296"]),
            ("unsignedShort", &["65535"], &["65536"]),
            (
                "decimal",
                &["1", "-1.5", "+.5", "5.", "0.0"],
                &[".", "1e3", "1.2.3", "", "INF"],
            ),
            (
                "double",
                &["1", "1.5e-3", "-INF", "+INF", "INF", "NaN", ".5E10", "5."],
                &["inf", "nan", "1e", "e3", "1.5e3.2", "-NaN"],
            ),
            ("float", &["3.4e38", "1e100"], &["abc"]),
            (
                "boolean",
                &["true", "false", "1", "0"],
                &["True", "yes", " true"],
            ),
        ] {
            for s in ok {
                assert_eq!(lexical(&xsd(dt), s), Some(true), "{dt} {s:?}");
            }
            for s in bad {
                assert_eq!(lexical(&xsd(dt), s), Some(false), "{dt} {s:?}");
            }
        }
        assert_eq!(lexical(vocab::OWL_RATIONAL, "1/3"), Some(true));
        assert_eq!(lexical(vocab::OWL_RATIONAL, "-4/2"), Some(true));
        for s in ["1/0", "1/+3", "1/-3", "1 / 3", "1", "1/3/4", "/3"] {
            assert_eq!(lexical(vocab::OWL_RATIONAL, s), Some(false), "{s}");
        }
        assert_eq!(lexical(vocab::OWL_REAL, "1"), Some(false));
    }

    #[test]
    fn strings() {
        assert_eq!(lexical(&xsd("string"), "a\tb\nc"), Some(true));
        assert_eq!(lexical(&xsd("string"), "a\u{1}b"), Some(false));
        assert_eq!(lexical(&xsd("normalizedString"), "a b"), Some(true));
        assert_eq!(lexical(&xsd("normalizedString"), "a\tb"), Some(false));
        assert_eq!(lexical(&xsd("token"), "a b"), Some(true));
        for s in [" a", "a ", "a  b", "a\nb"] {
            assert_eq!(lexical(&xsd("token"), s), Some(false), "{s:?}");
        }
        assert_eq!(lexical(&xsd("language"), "en-GB"), Some(true));
        assert_eq!(lexical(&xsd("language"), "x-private1"), Some(true));
        for s in ["", "en_GB", "toolonglang", "en-", "1en"] {
            assert_eq!(lexical(&xsd("language"), s), Some(false), "{s:?}");
        }
        assert_eq!(lexical(&xsd("Name"), "a:b"), Some(true));
        assert_eq!(lexical(&xsd("Name"), "1a"), Some(false));
        assert_eq!(lexical(&xsd("NCName"), "a-b.c"), Some(true));
        assert_eq!(lexical(&xsd("NCName"), "a:b"), Some(false));
        assert_eq!(lexical(&xsd("NMTOKEN"), "1a:b"), Some(true));
        assert_eq!(lexical(&xsd("NMTOKEN"), "a b"), Some(false));
        assert_eq!(lexical(&xsd("NMTOKEN"), ""), Some(false));
        assert_eq!(lexical(vocab::RDF_PLAIN_LITERAL, "abc@"), Some(true));
        assert_eq!(lexical(vocab::RDF_PLAIN_LITERAL, "a@b@en-GB"), Some(true));
        assert_eq!(lexical(vocab::RDF_PLAIN_LITERAL, "abc"), Some(false));
        assert_eq!(lexical(vocab::RDF_PLAIN_LITERAL, "abc@e_n"), Some(false));
        assert_eq!(lexical(&xsd("anyURI"), "not a uri, still fine"), Some(true));
    }

    #[test]
    fn binary_and_time() {
        assert_eq!(lexical(&xsd("hexBinary"), "0FB7"), Some(true));
        assert_eq!(lexical(&xsd("hexBinary"), ""), Some(true));
        assert_eq!(lexical(&xsd("hexBinary"), "0FB"), Some(false));
        assert_eq!(lexical(&xsd("hexBinary"), "0G"), Some(false));
        for s in ["", "AQID", "AQI=", "AQ==", "QU Jj", "YWJjZA=="] {
            assert_eq!(lexical(&xsd("base64Binary"), s), Some(true), "{s:?}");
        }
        for s in ["AQI", "A===", "AQJ=", "AR==", " AQID", "AQ  ID", "AQ*D"] {
            assert_eq!(lexical(&xsd("base64Binary"), s), Some(false), "{s:?}");
        }
        assert_eq!(lexical(&xsd("dateTime"), "2004-04-12T13:20:00"), Some(true));
        assert_eq!(
            lexical(&xsd("dateTime"), "2004-04-12T13:20:00-05:00"),
            Some(true)
        );
        assert_eq!(lexical(&xsd("dateTime"), "2004-04-12"), Some(false));
        assert_eq!(
            lexical(&xsd("dateTime"), "2004-13-12T13:20:00"),
            Some(false)
        );
        assert_eq!(
            lexical(&xsd("dateTimeStamp"), "2004-04-12T13:20:00Z"),
            Some(true)
        );
        assert_eq!(
            lexical(&xsd("dateTimeStamp"), "2004-04-12T13:20:00"),
            Some(false)
        );
    }

    #[test]
    fn xml_literals() {
        for s in [
            "",
            "text",
            "<a>b</a>",
            "<a x=\"1\" y='2'/>",
            "<a><b/>c&amp;d&#x41;&#65;</a>",
            "<!-- c --><?pi data?><![CDATA[<x>]]>",
            "a > b",
        ] {
            assert!(xml_content(s), "{s:?}");
        }
        for s in [
            "<a>",
            "</a>",
            "<a></b>",
            "<a><b></a></b>",
            "<a x=1/>",
            "<a x=\"1\" x=\"2\"/>",
            "a & b",
            "&#0;",
            "<!-- a -- b -->",
            "<?xml version=\"1.0\"?>",
            "<1a/>",
            "]]>",
        ] {
            assert!(!xml_content(s), "{s:?}");
        }
    }

    #[test]
    fn facet_spaces() {
        let int = Literal::typed("5", &xsd("integer"));
        let dbl = Literal::typed("5", &xsd("double"));
        let s = Literal::simple("[0-9]+");
        let min = xsd("minInclusive");
        let len = xsd("length");
        assert_eq!(facet_problem(&xsd("integer"), &min, &int), None);
        assert_eq!(facet_problem(&xsd("decimal"), &min, &int), None);
        assert!(facet_problem(&xsd("integer"), &min, &dbl).is_some());
        assert_eq!(facet_problem(&xsd("double"), &min, &dbl), None);
        assert!(facet_problem(&xsd("double"), &min, &int).is_some());
        assert!(facet_problem(&xsd("integer"), &len, &int).is_some());
        assert_eq!(facet_problem(&xsd("string"), &len, &int), None);
        assert!(
            facet_problem(&xsd("string"), &len, &Literal::typed("-1", &xsd("integer"))).is_some()
        );
        assert_eq!(facet_problem(&xsd("string"), &xsd("pattern"), &s), None);
        assert!(facet_problem(&xsd("string"), &xsd("pattern"), &int).is_some());
        assert!(facet_problem(&xsd("boolean"), &xsd("pattern"), &s).is_some());
        assert!(facet_problem(&xsd("string"), &xsd("totalDigits"), &int).is_some());
        assert_eq!(
            facet_problem(
                vocab::RDF_PLAIN_LITERAL,
                vocab::RDF_LANG_RANGE,
                &Literal::simple("en")
            ),
            None
        );
        let stamp = Literal::typed("2000-01-01T00:00:00Z", &xsd("dateTime"));
        let local_time = Literal::typed("2000-01-01T00:00:00", &xsd("dateTime"));
        assert_eq!(facet_problem(&xsd("dateTime"), &min, &local_time), None);
        assert_eq!(facet_problem(&xsd("dateTimeStamp"), &min, &stamp), None);
        assert!(facet_problem(&xsd("dateTimeStamp"), &min, &local_time).is_some());
        assert_eq!(facet_problem("http://ex.org/dt", &min, &int), None);
    }

    #[test]
    fn facet_values_are_judged_by_their_data_values() {
        let (len, pat) = (xsd("length"), xsd("pattern"));
        let string = xsd("string");
        let lit = |v: &str, dt: &str| Literal::typed(v, &xsd(dt));
        for v in [
            lit("3.0", "decimal"),
            lit("-0", "integer"),
            lit("3", "unsignedByte"),
            Literal::typed("6/2", vocab::OWL_RATIONAL),
            Literal::typed(
                "18446744073709551616/18446744073709551616",
                vocab::OWL_RATIONAL,
            ),
            Literal::typed("100000000000000000000000000000/10", vocab::OWL_RATIONAL),
        ] {
            assert_eq!(facet_problem(&string, &len, &v), None, "{v:?}");
        }
        for v in [
            lit("3.5", "decimal"),
            lit("-1.0", "decimal"),
            Literal::typed("7/2", vocab::OWL_RATIONAL),
            Literal::typed(
                "18446744073709551617/18446744073709551616",
                vocab::OWL_RATIONAL,
            ),
            lit("3", "double"),
            lit("x", "decimal"),
        ] {
            assert!(facet_problem(&string, &len, &v).is_some(), "{v:?}");
        }
        assert_eq!(facet_problem(&string, &pat, &lit("a", "token")), None);
        assert_eq!(
            facet_problem(
                &string,
                &pat,
                &Literal::typed("a+@", vocab::RDF_PLAIN_LITERAL)
            ),
            None
        );
        assert!(
            facet_problem(
                &string,
                &pat,
                &Literal::typed("a@en", vocab::RDF_PLAIN_LITERAL)
            )
            .is_some()
        );
    }

    #[test]
    fn patterns_and_language_ranges_follow_their_grammars() {
        for p in [
            "a+",
            r"\i\c*",
            "[a-z-[aeiou]]",
            r"\p{IsBasicLatin}+",
            r"\P{Lu}",
            r"\d{3}-\d{4}",
            "[a--[b]]",
            "a{0001,10}",
            "a{2,}b{0,1}",
            "[^-a-z]",
            "^a$",
            "(a|b)*|",
            "",
        ] {
            assert!(pattern(p), "{p:?}");
        }
        for p in [
            "[",
            "a{",
            "(a",
            r"\p{IsBasicLatin",
            "\\",
            "(?i)a",
            "(?:a)",
            r"\bword\b",
            "a{3,2}",
            "[z-a]",
            r"\p{Xx}",
            "a**",
            "[]",
            r"\P{Cs}",
            r"\p{Cs}",
            "a{340282366920938463463374607431768211456,340282366920938463463374607431768211455}",
            "a{10,9}",
        ] {
            assert!(!pattern(p), "{p:?}");
        }
        let deep = format!("{}a{}", "(".repeat(30_000), ")".repeat(30_000));
        assert!(!pattern(&deep));
        let fine = format!("{}a{}", "(".repeat(100), ")".repeat(100));
        assert!(pattern(&fine));
        for r in ["en", "*", "de-*-DE", "en-US", "zh-Hant-1996"] {
            assert!(language_range(r), "{r:?}");
        }
        for r in ["en_US", "", "en-", "toolongtag", "-en", "1en"] {
            assert!(!language_range(r), "{r:?}");
        }
        let lr = vocab::RDF_LANG_RANGE;
        let plain = vocab::RDF_PLAIN_LITERAL;
        assert!(facet_problem(plain, lr, &Literal::simple("en_US")).is_some());
        assert!(facet_problem(&xsd("string"), &xsd("pattern"), &Literal::simple("[")).is_some());
    }

    #[test]
    fn xml_literals_need_known_entities_and_xml_characters() {
        let xml = |s: &str| lexical(vocab::RDF_XML_LITERAL, s);
        assert_eq!(namespaces("<a>&amp;&lt;&#65;&#x42;</a>"), Some(true));
        assert_eq!(xml("<a>&unknown;</a>"), Some(false));
        assert_eq!(xml("<a b=\"&nbsp;\"/>"), Some(false));
        assert_eq!(xml("<?pi ok?>"), Some(true));
        assert_eq!(xml("<?pi \u{1}?>"), Some(false));
    }

    // These tests cover the XMLLiteral namespace check, a necessary condition of the
    // lexical space. Positive cases call the namespace pass alone, since their
    // spellings are well-formed but not all canonical (the canonical tests are below).
    fn namespaces(s: &str) -> Option<bool> {
        Some(xml_content(s))
    }
    #[test]
    fn xml_literal_namespaces_reject_undeclared_element_prefixes() {
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, "<p:a/>"), Some(false));
    }

    #[test]
    fn xml_literal_namespaces_reject_undeclared_attribute_prefixes() {
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, "<a p:x='1'/>"), Some(false));
    }

    #[test]
    fn xml_literal_namespaces_require_qname_components() {
        for xml in [
            "<a:b:c xmlns:a='urn:u'/>",
            "<:a/>",
            "<a: xmlns:a='urn:u'/>",
            "<a xmlns:p='urn:u' p:x:y='1'/>",
            "<a :x='1'/>",
        ] {
            assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false), "{xml:?}");
        }
    }

    #[test]
    fn xml_literal_namespaces_reject_wrong_xml_binding() {
        let xml = "<a xmlns:xml='urn:wrong' xml:lang='en'/>";
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false));
    }

    #[test]
    fn xml_literal_namespaces_reject_aliases_for_the_xml_namespace() {
        for xml in [
            "<a xmlns:p='http://www.w3.org/XML/1998/namespace'/>",
            "<a xmlns='http://www.w3.org/XML/1998/namespace'/>",
        ] {
            assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false), "{xml:?}");
        }
    }

    #[test]
    fn xml_literal_namespaces_reject_xmlns_declarations() {
        let xml = "<a xmlns:xmlns='urn:u'/>";
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false));
    }

    #[test]
    fn xml_literal_namespaces_reject_aliases_for_the_xmlns_namespace() {
        for xml in [
            "<a xmlns:p='http://www.w3.org/2000/xmlns/'/>",
            "<a xmlns='http://www.w3.org/2000/xmlns/'/>",
        ] {
            assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false), "{xml:?}");
        }
    }

    #[test]
    fn xml_literal_namespaces_reject_xmlns_element_prefixes() {
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, "<xmlns:a/>"), Some(false));
    }

    #[test]
    fn xml_literal_namespaces_reject_prefixed_undeclarations() {
        let xml = "<a xmlns:p=''/>";
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false));
    }

    #[test]
    fn xml_literal_namespaces_require_unique_expanded_attributes() {
        let xml = "<a xmlns:p='urn:u' xmlns:q='urn:u' p:x='1' q:x='2'/>";
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false));
    }

    #[test]
    fn xml_literal_namespaces_decode_references_before_attribute_uniqueness() {
        let xml = "<a xmlns:p='urn:ns' xmlns:q='urn:n&#115;' p:x='1' q:x='2'/>";
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false));
    }

    #[test]
    fn xml_literal_namespaces_decode_references_before_reserved_binding_checks() {
        let xml = "<a xmlns:p='http://www.w3.org/&#x58;ML/1998/namespace'/>";
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false));
    }

    #[test]
    fn xml_literal_namespaces_do_not_leak_child_or_empty_element_bindings() {
        for xml in [
            "<a xmlns:p='urn:u'/><p:b/>",
            "<a><b xmlns:p='urn:u'><p:c/></b><p:d/></a>",
            "<a><b xmlns:p='urn:u'/><p:c/></a>",
        ] {
            assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false), "{xml:?}");
        }
    }

    #[test]
    fn xml_literal_namespaces_normalize_literal_attribute_whitespace() {
        for xml in [
            "<a xmlns:p='urn:a\r\nb' xmlns:q='urn:a b' p:x='1' q:x='2'/>",
            "<a xmlns:p='urn:a\tb' xmlns:q='urn:a&#x20;b' p:x='1' q:x='2'/>",
        ] {
            // Both declarations have the same normalized name, so attributes
            // cannot become distinct by comparing the raw declaration spelling.
            assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false), "{xml:?}");
        }
    }

    #[test]
    fn xml_literal_namespaces_keep_well_scoped_legacy_fragment_forms() {
        for xml in [
            "<p:a xmlns:p='urn:u'/>",
            "<a xmlns:p='urn:u' p:x='1'/>",
            "<a xml:lang='en' xml:space='preserve'/>",
            "<a xmlns:xml='http://www.w3.org/XML/1998/namespace' xml:lang='en'/>",
            "<a xmlns:xml='http://www.w3.org/&#x58;ML/1998/namespace'/>",
            "<a xmlns='urn:u'><b xmlns=''/></a>",
            "<a xmlns:p='urn:u'><p:b/></a><c/>",
            "<p:a xmlns:p='relative/path'/>",
            "<π:δ xmlns:π='urn:greek' π:κ='v'/>",
        ] {
            assert_eq!(namespaces(xml), Some(true), "{xml:?}");
        }
    }

    #[test]
    fn xml_literal_namespaces_do_not_apply_the_default_to_attributes() {
        let xml = "<a xmlns='urn:u' xmlns:p='urn:u' x='1' p:x='2'/>";
        assert_eq!(namespaces(xml), Some(true));
    }

    #[test]
    fn xml_literal_namespaces_restore_shadowed_bindings() {
        let xml = "<a xmlns:p='urn:outer'>\
                   <b xmlns:p='urn:inner' xmlns:q='urn:outer' p:x='1' q:x='2'/>\
                   <c xmlns:q='urn:inner' p:x='1' q:x='2'/>\
                   </a>";
        assert_eq!(namespaces(xml), Some(true));
    }

    #[test]
    fn xml_literal_namespaces_compare_namespace_strings_without_iri_rewriting() {
        for xml in [
            "<a xmlns:p='urn:Case' xmlns:q='urn:case' p:x='1' q:x='2'/>",
            "<a xmlns:p='urn:u:%61' xmlns:q='urn:u:a' p:x='1' q:x='2'/>",
        ] {
            assert_eq!(namespaces(xml), Some(true), "{xml:?}");
        }
    }

    #[test]
    fn xml_literal_namespaces_ignore_namespace_looking_markup_in_data() {
        let xml = "<a><!-- <p:missing/> --><![CDATA[<p:missing/>]]><?pi p:missing?></a>";
        assert_eq!(namespaces(xml), Some(true));
    }

    #[test]
    fn xml_literal_namespaces_do_not_introduce_a_validity_depth_ceiling() {
        let xml = format!(
            "<r xmlns:p='urn:u'>{}{}</r>",
            "<p:n>".repeat(2048),
            "</p:n>".repeat(2048)
        );
        assert_eq!(namespaces(&xml), Some(true));
    }

    #[test]
    fn xml_literal_namespaces_allow_many_distinct_expanded_attributes() {
        let mut xml = String::from("<a");
        for i in 0..512 {
            xml.push_str(&format!(" xmlns:p{i}='urn:ns:{i}'"));
        }
        for i in 0..512 {
            xml.push_str(&format!(" p{i}:x='v'"));
        }
        xml.push_str("/>");
        assert_eq!(namespaces(&xml), Some(true));
    }

    #[test]
    fn xml_literal_namespaces_keep_lexical_end_tag_matching() {
        let xml = "<p:a xmlns:p='urn:u' xmlns:q='urn:u'></q:a>";
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false));
    }

    #[test]
    fn xml_literal_namespace_normalization_preserves_reference_whitespace() {
        assert_eq!(
            xml_namespace_value(" a\r\nb\rc\td\ne &#xA;&#x9;&#xD;&amp;&lt;&gt;&quot;&apos; "),
            Some(Cow::Owned(" a b c d e \n\t\r&<>\"' ".to_string()))
        );
        assert!(matches!(
            xml_namespace_value(" urn:unchanged  spelling "),
            Some(Cow::Borrowed(" urn:unchanged  spelling "))
        ));
        assert_ne!(
            xml_namespace_value("urn:a&#x9;b"),
            xml_namespace_value("urn:a b")
        );
        assert_eq!(
            xml_namespace_value("urn:a\tb"),
            xml_namespace_value("urn:a b")
        );
        assert!(!xml_content(
            "<e xmlns:p='urn:a&#x9;b' xmlns:q='urn:a b' p:x='1' q:x='2'/>"
        ));
        assert!(!xml_content(
            "<e xmlns:p='urn:a\tb' xmlns:q='urn:a b' p:x='1' q:x='2'/>"
        ));
    }

    #[test]
    fn xml_literal_namespace_declarations_apply_to_the_whole_start_tag() {
        assert!(xml_content(
            "<p:e p:x='1' xmlns:p='urn:p'><p:f q:x='2' xmlns:q='urn:q'/></p:e>"
        ));
        assert!(!xml_content(
            "<p:e p:x='1' q:x='2' xmlns:q='urn:p' xmlns:p='urn:p'/>"
        ));
    }

    #[test]
    fn xml_literal_namespace_normalized_bindings_restore_across_siblings() {
        assert!(xml_content(
            "<e xmlns:p='urn:a&amp;b'><p:e xmlns:p='urn:other'/><p:f/></e>"
        ));
        assert!(!xml_content(
            "<e xmlns:p='urn:a&amp;b'><p:e xmlns:p='urn:other'/><f \
             xmlns:q='urn:a&#38;b' p:x='1' q:x='2'/></e>"
        ));
        assert!(xml_content(
            "<e xmlns:p='urn:a&amp;b'/><e xmlns:p='urn:other' p:x='1'/>"
        ));
    }

    #[test]
    fn xml_literal_namespace_uri_reference_syntax() {
        for xml in [
            "<p:a xmlns:p='urn:a b'/>",
            "<a xmlns='urn:%'/>",
            "<p:a xmlns:p='urn:%GG'/>",
            "<p:a xmlns:p='urn:a&#x9;b'/>",
            "<a xmlns:unused='urn:a&#xA;b'/>",
            "<a xmlns='urn:a&#xD;b'/>",
            "<a xmlns='urn:a&lt;b'/>",
            "<a xmlns='urn:a&#34;b'/>",
            "<a xmlns='http://['/>",
            "<a xmlns='urn:é'/>",
            "<a xmlns='urn:a\tb'/>",
            "<a xmlns='urn:a\r\nb'/>",
            "<a xmlns='urn:a\rb'/>",
        ] {
            assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false), "{xml:?}");
        }
    }

    #[test]
    fn xml_literal_namespace_uri_reference_controls() {
        for namespace in [
            "relative/path",
            "../relative",
            "#fragment",
            "?query",
            "urn:u:%61",
            "urn:u:%6a",
            "urn:u:a",
            "urn:Case",
            "urn:case",
            "http://example.org/path?x=1&amp;y=2#f",
            "http://[::1]/",
            "http://[v1.a]/",
            "urn:encoded:%20%09%0A%0D",
        ] {
            let xml = format!("<p:a xmlns:p='{namespace}' p:x='1'/>");
            assert_eq!(namespaces(&xml), Some(true), "{xml:?}");
        }
        for xml in [
            "<a xmlns='urn:outer'><b xmlns=''/></a>",
            "<xml:a xml:lang='en'/>",
            "<xml:a xmlns:xml='http://www.w3.org/XML/1998/namespace'/>",
            "<a xmlns:p='urn:Case' xmlns:q='urn:case' p:x='1' q:x='2'/>",
            "<a xmlns:p='urn:u:%61' xmlns:q='urn:u:a' p:x='1' q:x='2'/>",
            "<a xmlns:p='urn:u:%6a' xmlns:q='urn:u:%6A' p:x='1' q:x='2'/>",
        ] {
            assert_eq!(namespaces(xml), Some(true), "{xml:?}");
        }
        let aliased = "<a xmlns:p='urn:a&amp;b' xmlns:q='urn:a&#38;b' p:x='1' q:x='2'/>";
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, aliased), Some(false));
    }

    #[test]
    fn xml_literal_namespace_rejects_nonxml_hex_reference_spelling() {
        for xml in [
            "&#x+41;",
            "<p:a xmlns:p='urn:&#x+41;'/>",
            "<a x='&#x+41;'/>",
            "&#x;",
            "&#X41;",
            "&#x-41;",
            "&#x4+1;",
            "&#x 41;",
            "&#xD800;",
            "&#x0;",
            "&#x110000;",
        ] {
            assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false), "{xml:?}");
        }
        for xml in [
            "&#x41;&#xAF;&#xaf;&#x000041;&#65;&amp;&lt;&gt;&quot;&apos;",
            "<a x='&#x41;&#65;'/>",
            "<p:a xmlns:p='urn:&#x41;'/>",
        ] {
            assert_eq!(namespaces(xml), Some(true), "{xml:?}");
        }
        assert_eq!(
            xml_namespace_value("&#x9;&#xA;&#xD;"),
            Some(Cow::Owned("\t\n\r".to_string()))
        );
    }

    #[test]
    fn xml_literal_namespace_rejects_comment_trailing_hyphen() {
        for xml in [
            "<a><!--x---></a>",
            "<!--x--->",
            "<!----->",
            "<!--x--y-->",
            "<!--x",
            "<!--\u{1}-->",
        ] {
            assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false), "{xml:?}");
        }
        for xml in [
            "<!---->",
            "<!--x-->",
            "<!--x-y-->",
            "<a><!-- <p:undeclared/> --></a>",
        ] {
            assert_eq!(namespaces(xml), Some(true), "{xml:?}");
        }
    }

    // Exclusive XML Canonicalization 1.0 with comments and an empty prefix list, whose
    // forms RDF Concepts 2004 §5.1 maps one-to-one onto XML values (item 663).
    fn canonical(s: &str) -> bool {
        xml_content(s) && xml_canonical(s)
    }

    fn form(s: &str) -> String {
        xml_literal_value(s)
            .expect("a well-formed literal")
            .into_owned()
    }

    /// Every spelling of the tests: canonical or not, well-formed or not.
    const SPELLINGS: &[&str] = &[
        "",
        "text",
        "<a></a>",
        "<a/>",
        "<a />",
        "<a ></a>",
        "<a  b=\"1\"></a>",
        "<a b = '1'></a>",
        "<a\tb=\"1\"></a>",
        "<a\nb=\"1\"></a>",
        "<a b=\"1\" ></a>",
        "<a></a >",
        "a > b",
        "&#65;",
        "&#x41;",
        "&quot;",
        "&apos;",
        "&#xd;",
        "&#13;",
        "&#xA;",
        "<![CDATA[x<y>&]]>",
        "<![CDATA[]]>",
        "a\rb",
        "a\r\nb",
        "a &gt; b",
        "<a b=\"&gt;\"></a>",
        "<a b=\"&apos;\"></a>",
        "<a b=\"&#65;\"></a>",
        "<a b=\"x\ty\"></a>",
        "<a b=\"x\ny\"></a>",
        "<a b=\"x\r\ny\"></a>",
        "<a b='\"'></a>",
        "<a b=\"&#x9;&#xA;&#xD;\"></a>",
        "<a b=\"1\" xmlns=\"urn:u\"></a>",
        "<p:a xmlns:q=\"urn:v\" xmlns:p=\"urn:u\" q:x=\"1\"></p:a>",
        "<a xmlns:p=\"urn:u\" xmlns=\"urn:d\" p:x=\"1\"></a>",
        "<a c=\"1\" b=\"2\"></a>",
        "<a xmlns:p=\"urn:u\" p:x=\"1\" b=\"2\"></a>",
        "<a xmlns:p=\"urn:v\" xmlns:q=\"urn:u\" p:x=\"1\" q:x=\"2\"></a>",
        "<a xmlns:p=\"urn:u\"></a>",
        "<a xmlns:p=\"urn:u\"><p:b></p:b></a>",
        "<p:a xmlns=\"urn:d\" xmlns:p=\"urn:u\"></p:a>",
        "<p:a xmlns:p=\"urn:u\"><p:b xmlns:p=\"urn:u\"></p:b></p:a>",
        "<a xmlns=\"urn:u\"><b xmlns=\"urn:u\"></b></a>",
        "<a xmlns=\"\"></a>",
        "<a xmlns=\"urn:u\"><b xmlns=\"\"></b></a>",
        "<a xmlns='urn:u'><p:b xmlns:p='urn:p'><c/></p:b></a>",
        "<a xmlns:xml=\"http://www.w3.org/XML/1998/namespace\" xml:lang=\"en\"></a>",
        "<?pi ?>",
        "<?pi  data?>",
        "<?pi\tdata?>",
        "<?pi\ndata?>",
        "<?pi data?>",
        "<!-- c\r\n d -->",
        "<p:a xmlns:p='urn:u'><b><p:c/><p:d/></b></p:a>",
        "<π:δ xmlns:π='urn:greek' π:κ='v'/>",
        "<a>",
        "<p:a/>",
        "&nbsp;",
    ];

    /// Canonicalization fails on a relative namespace URI (Canonical XML 1.0 §2.1), so
    /// content that declares one has no canonical form, no value to compare and no
    /// spelling in the lexical space, even when it is written the way a canonical form
    /// would be (item 1743).
    #[test]
    fn relative_namespace_names_have_no_xml_value() {
        for xml in [
            "<p:a xmlns:p='relative/path'/>",
            "<a xmlns='../relative'/>",
            "<a xmlns:p='#fragment' p:x='1'/>",
            "<p:a xmlns:p='relative/path'></p:a>",
            "<a xmlns='urn:u'><b xmlns='rel'/></a>",
            "<p:a xmlns:p=\"relative/path\"></p:a>",
            "<p:a xmlns:p=\"relative\"></p:a>",
            "<a xmlns=\"../relative\"></a>",
            "<a xmlns:p=\"#fragment\" p:x=\"1\"></a>",
            "<a xmlns=\"urn:u\"><b xmlns=\"rel\"></b></a>",
        ] {
            assert_eq!(lexical(vocab::RDF_XML_LITERAL, xml), Some(false), "{xml:?}");
            assert_eq!(xml_literal_value(xml), None, "{xml:?}");
        }
        // an absolute name and the undeclaration of the default keep their value
        for xml in [
            "<p:a xmlns:p='urn:u'></p:a>",
            "<a xmlns='urn:u'><b xmlns=''></b></a>",
            "<a xmlns:p='http://ex.org/a#' p:x='1'></a>",
        ] {
            assert!(xml_literal_value(xml).is_some(), "{xml:?}");
        }
    }

    #[test]
    fn xml_canonical_form_agrees_with_the_recognizer_and_is_idempotent() {
        for s in SPELLINGS {
            if !xml_content(s) {
                assert_eq!(xml_literal_value(s), None, "{s:?}");
                continue;
            }
            let c = form(s);
            assert!(canonical(&c), "{s:?} -> {c:?}");
            assert_eq!(form(&c), c, "idempotent {s:?}");
            assert_eq!(canonical(s), c == *s, "{s:?} -> {c:?}");
        }
    }

    #[test]
    fn xml_canonical_forms_of_spellings() {
        for (s, c) in [
            ("<a/>", "<a></a>"),
            ("<a  y='2' x=\"1\"/>", "<a x=\"1\" y=\"2\"></a>"),
            ("a\r\nb &#65; &quot; &#13;", "a\nb A \" &#xD;"),
            ("<![CDATA[x<y>&]]>", "x&lt;y&gt;&amp;"),
            (
                "<a b=\"x\ty\r\nz\" c='&apos;&#9;'/>",
                "<a b=\"x y z\" c=\"'&#x9;\"></a>",
            ),
            ("<?pi   data ?><?pi ?>", "<?pi data ?><?pi?>"),
            // a declaration moves down to the elements that use it
            (
                "<a xmlns:p='urn:u'><p:b/><p:c/></a>",
                "<a><p:b xmlns:p=\"urn:u\"></p:b><p:c xmlns:p=\"urn:u\"></p:c></a>",
            ),
            // and an empty default is written where an output ancestor had one
            (
                "<a xmlns='urn:u'><p:b xmlns:p='urn:p'><c xmlns=''/></p:b></a>",
                "<a xmlns=\"urn:u\"><p:b xmlns:p=\"urn:p\"><c xmlns=\"\"></c></p:b></a>",
            ),
            (
                "<a xmlns:q='urn:a' xmlns:p='urn:b' p:x='1' q:x='2' y='3'/>",
                "<a xmlns:p=\"urn:b\" xmlns:q=\"urn:a\" y=\"3\" q:x=\"2\" p:x=\"1\"></a>",
            ),
            (
                "<a xml:lang='en' xmlns:xml='http://www.w3.org/XML/1998/namespace'/>",
                "<a xml:lang=\"en\"></a>",
            ),
        ] {
            assert_eq!(form(s), c, "{s:?}");
        }
    }

    // WebOnt-miscellaneous-202 to 204 of the W3C OWL 2 test cases: insignificant
    // whitespace inside tags is not significant, leading text is, and declarations
    // the content does not use go away (as the RDF/XML reader writes them).
    #[test]
    fn xml_values_of_the_webont_miscellaneous_cases() {
        let xhtml = "http://www.w3.org/1999/xhtml";
        let reader = format!(
            "<br xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns=\"{xhtml}\"></br>\n\
             <img src=\"vn.png\" alt=\"Venn diagram\" longdesc=\"vn.html\" title=\"Venn\" \
             xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns=\"{xhtml}\"></img>"
        );
        let other = format!(
            "<br xmlns=\"{xhtml}\"\n></br>\n<img xmlns=\"{xhtml}\"\nsrc=\"vn.png\" title=\n\"Venn\" alt\n\
             =\"Venn diagram\" longdesc=\n\"vn.html\" />"
        );
        let expected = format!(
            "<br xmlns=\"{xhtml}\"></br>\n<img xmlns=\"{xhtml}\" alt=\"Venn diagram\" \
             longdesc=\"vn.html\" src=\"vn.png\" title=\"Venn\"></img>"
        );
        assert_eq!(form(&reader), expected);
        assert_eq!(form(&other), expected);
        assert_ne!(form(&format!("\n{reader}\n")), expected);
        let span = format!(
            "<span xml:lang=\"en\" xmlns:owl=\"http://www.w3.org/2002/07/owl#\" xmlns=\"{xhtml}\">\n  <b>Bad!</b></span>"
        );
        assert_eq!(
            form(&span),
            format!("<span xmlns=\"{xhtml}\" xml:lang=\"en\">\n  <b>Bad!</b></span>")
        );
        // the upstream reader's spelling is outside the strict lexical space (item 1743),
        // and the patched reader writes the canonical form, which is inside it
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, &reader), Some(false));
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, &expected), Some(true));
    }

    #[test]
    fn xml_canonical_forms_are_bounded() {
        // a declaration on the root that every one of many children uses is written on
        // each child, which a bound of a few times the spelling stops
        let mut s = String::from("<a xmlns:p='urn:a-rather-long-namespace-name-to-repeat'>");
        for _ in 0..2000 {
            s.push_str("<p:b/>");
        }
        s.push_str("</a>");
        assert!(xml_content(&s));
        assert_eq!(xml_literal_value(&s), None);
        assert_eq!(lexical(vocab::RDF_XML_LITERAL, &s), Some(false));
        assert!(lexical_scratch(vocab::RDF_XML_LITERAL, &s) >= xml_canonical_cap(&s));
    }

    #[test]
    fn xml_canonical_accepts_canonical_forms() {
        for xml in [
            "",
            "text",
            "<a></a>",
            "<a b=\"1\" c=\"2\">x</a>",
            "a &gt; b &amp; c &lt; d",
            "line\nbreak\ttab &#xD;",
            "<a b=\"&amp;&lt;&quot;&#x9;&#xA;&#xD;>'\"></a>",
            "<!-- c --><?pi data?><?pi?>",
            "<?pi data with  inner  spaces ?>",
            "<p:a xmlns:p=\"urn:u\"></p:a>",
            "<a xmlns=\"urn:u\"><b></b></a>",
            "<a xmlns=\"urn:u\"><b xmlns=\"\"></b></a>",
            "<a xmlns:p=\"urn:u\" p:x=\"1\"></a>",
            "<a xmlns:p=\"urn:u\" xmlns:q=\"urn:v\" p:x=\"1\" q:x=\"2\"></a>",
            "<a xmlns:p=\"urn:v\" xmlns:q=\"urn:u\" q:x=\"2\" p:x=\"1\"></a>",
            "<a b=\"1\" xml:lang=\"en\"></a>",
            "<p:a xmlns:p=\"urn:u\"><p:b></p:b></p:a>",
            "<p:a xmlns:p=\"urn:u\"><p:b xmlns:p=\"urn:v\"></p:b></p:a>",
            "<a></a><b></b>",
            "<π:δ xmlns:π=\"urn:greek\" π:κ=\"v\"></π:δ>",
        ] {
            assert!(canonical(xml), "{xml:?}");
        }
    }

    #[test]
    fn xml_canonical_requires_start_end_pairs_and_tag_whitespace() {
        for xml in [
            "<a/>",
            "<a />",
            "<a ></a>",
            "<a  b=\"1\"></a>",
            "<a b = \"1\"></a>",
            "<a\tb=\"1\"></a>",
            "<a\nb=\"1\"></a>",
            "<a b=\"1\" ></a>",
            "<a></a >",
            "<a b='1'></a>",
        ] {
            assert!(xml_content(xml), "well-formed {xml:?}");
            assert!(!canonical(xml), "{xml:?}");
        }
    }

    #[test]
    fn xml_canonical_text_escapes() {
        for xml in [
            "a > b",
            "&#65;",
            "&#x41;",
            "&quot;",
            "&apos;",
            "&#xd;",
            "&#13;",
            "&#xA;",
            "<![CDATA[x]]>",
            "<![CDATA[]]>",
            "a\rb",
            "a\r\nb",
        ] {
            assert!(xml_content(xml), "well-formed {xml:?}");
            assert!(!canonical(xml), "{xml:?}");
        }
    }

    #[test]
    fn xml_canonical_attribute_escapes() {
        for xml in [
            "<a b=\"&gt;\"></a>",
            "<a b=\"&apos;\"></a>",
            "<a b=\"&#65;\"></a>",
            "<a b=\"&#xa;\"></a>",
            "<a b=\"x\ty\"></a>",
            "<a b=\"x\ny\"></a>",
            "<a b='\"'></a>",
        ] {
            assert!(xml_content(xml), "well-formed {xml:?}");
            assert!(!canonical(xml), "{xml:?}");
        }
    }

    #[test]
    fn xml_canonical_orders_declarations_and_attributes() {
        for xml in [
            // attributes before a namespace declaration
            "<a b=\"1\" xmlns=\"urn:u\"></a>",
            // prefixes out of order, and the default after a prefix
            "<p:a xmlns:q=\"urn:v\" xmlns:p=\"urn:u\" q:x=\"1\"></p:a>",
            "<a xmlns:p=\"urn:u\" xmlns=\"urn:d\" p:x=\"1\"></a>",
            // local names out of order without a namespace
            "<a c=\"1\" b=\"2\"></a>",
            // a namespaced attribute before an unqualified one
            "<a xmlns:p=\"urn:u\" p:x=\"1\" b=\"2\"></a>",
            // attributes ordered by prefix rather than by namespace URI
            "<a xmlns:p=\"urn:v\" xmlns:q=\"urn:u\" p:x=\"1\" q:x=\"2\"></a>",
        ] {
            assert!(xml_content(xml), "well-formed {xml:?}");
            assert!(!canonical(xml), "{xml:?}");
        }
    }

    #[test]
    fn xml_canonical_renders_only_visibly_used_namespaces() {
        for xml in [
            // a declaration that the element does not use
            "<a xmlns:p=\"urn:u\"></a>",
            "<a xmlns:p=\"urn:u\"><p:b></p:b></a>",
            // the default declared on a prefixed element
            "<p:a xmlns=\"urn:d\" xmlns:p=\"urn:u\"></p:a>",
            // a redundant declaration that the nearest using ancestor already rendered
            "<p:a xmlns:p=\"urn:u\"><p:b xmlns:p=\"urn:u\"></p:b></p:a>",
            "<a xmlns=\"urn:u\"><b xmlns=\"urn:u\"></b></a>",
            // an empty default with no default in effect
            "<a xmlns=\"\"></a>",
            // the xml namespace is never declared
            "<a xmlns:xml=\"http://www.w3.org/XML/1998/namespace\" xml:lang=\"en\"></a>",
        ] {
            assert!(xml_content(xml), "well-formed {xml:?}");
            assert!(!canonical(xml), "{xml:?}");
        }
    }

    #[test]
    fn xml_canonical_forms_keep_the_implicit_xml_prefix_on_elements() {
        // `xml` is bound without a declaration, on an element name as on an attribute
        for (s, c) in [
            ("<xml:example/>", "<xml:example></xml:example>"),
            ("<xml:example></xml:example>", "<xml:example></xml:example>"),
            (
                "<xml:example xml:lang='en'><xml:b/></xml:example>",
                "<xml:example xml:lang=\"en\"><xml:b></xml:b></xml:example>",
            ),
            (
                "<a xmlns='urn:d'><xml:b/></a>",
                "<a xmlns=\"urn:d\"><xml:b></xml:b></a>",
            ),
        ] {
            assert!(xml_content(s), "well-formed {s:?}");
            assert_eq!(form(s), c, "{s:?}");
            assert!(canonical(c), "{c:?}");
        }
        assert_eq!(
            xml_literal_value("<xml:example/>"),
            xml_literal_value("<xml:example></xml:example>")
        );
    }

    #[test]
    fn xml_canonical_declarations_find_the_prefixes_of_many_attributes() {
        // every declaration is used by one attribute among many, so each lookup is one of
        // the prefixes collected once for the tag
        let n = 2000;
        let declarations: Vec<String> = (0..n)
            .map(|i| format!(" xmlns:p{i:05}=\"urn:p{i:05}\""))
            .collect();
        let attributes: Vec<String> = (0..n).map(|i| format!(" p{i:05}:a=\"1\"")).collect();
        let used = format!("<a{}{}></a>", declarations.concat(), attributes.concat());
        assert!(canonical(&used));
        // the last declaration has no attribute of its prefix
        let unused = format!(
            "<a{} xmlns:z=\"urn:z\"{}></a>",
            declarations.concat(),
            attributes.concat()
        );
        assert!(xml_content(&unused));
        assert!(!canonical(&unused));
    }

    #[test]
    fn xml_canonical_processing_instructions() {
        for xml in ["<?pi ?>", "<?pi  data?>", "<?pi\tdata?>", "<?pi\ndata?>"] {
            assert!(xml_content(xml), "well-formed {xml:?}");
            assert!(!canonical(xml), "{xml:?}");
        }
    }

    #[test]
    fn xml_canonical_keeps_well_formedness_necessary() {
        for xml in ["<a>", "<p:a></p:a>", "<a></b>", "&nbsp;", "]]&gt;"] {
            if !xml_content(xml) {
                assert!(!canonical(xml), "{xml:?}");
            }
        }
        // the scratch bound covers the canonical pass's declarations and attributes
        let xml = "<a xmlns:p=\"urn:u\" p:x=\"1\" b=\"2\"></a>";
        assert!(lexical_scratch(vocab::RDF_XML_LITERAL, xml) > 0);
    }
}
