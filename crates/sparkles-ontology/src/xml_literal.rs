//! The lexical space and value space of `rdf:XMLLiteral` (RDF Concepts 2004 §5.1), which
//! OWL 2 §4.8 takes, and the canonicalization of XML literal content where loaders read
//! it (items 663 and 1743).
//!
//! The lexical space holds only namespace-well-formed, self-contained XML content that
//! is already in exclusive canonical form (Exclusive XML Canonicalization 1.0 with
//! comments and an empty InclusiveNamespaces PrefixList). The RDF/XML reader writes the
//! content of `rdf:parseType="Literal"` with every namespace declaration in scope and
//! the source's attribute order, so [`canonical_quad`] rewrites such a literal to its
//! canonical form as the loaders read it. A literal written in another syntax keeps its
//! spelling, and a noncanonical one is ill-typed.
//!
//! ```
//! use sparkles_ontology::xml_literal::{lexical, xml_literal_value};
//! assert!(lexical("<a x=\"1\" y=\"2\"></a>"));
//! assert!(!lexical("<a y='2' x='1'/>"));
//! assert_eq!(xml_literal_value("<a y='2' x='1'/>").unwrap(), "<a x=\"1\" y=\"2\"></a>");
//! ```

use crate::vocab;
use oxrdf::{Literal, Quad, Term, Triple};
use sparkles_budget::sizes::{btree_map_bytes, btree_set_bytes};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// Whether `s` is in the lexical space of `rdf:XMLLiteral`: namespace-well-formed,
/// self-contained XML content that is its own exclusive canonical form (RDF Concepts
/// 2004 §5.1). A relative namespace URI is accepted, as the namespace check accepts it,
/// though such content has no value that canonicalization defines.
pub fn lexical(s: &str) -> bool {
    xml_content(s) && xml_canonical(s)
}

/// The canonical form of an `rdf:XMLLiteral` spelling that a loader reads, when it
/// differs from the spelling: `None` when `s` is canonical already, is not
/// namespace-well-formed XML content, or has a canonical form past [`xml_canonical_cap`],
/// and in those cases the spelling is kept as it is.
pub fn ingest_form(s: &str) -> Option<String> {
    if !xml_content(s) || xml_canonical(s) {
        return None;
    }
    xml_canonicalize(s, xml_canonical_cap(s))
}

/// `l` with its canonical spelling when it is an `rdf:XMLLiteral` whose spelling
/// [`ingest_form`] rewrites, and `None` otherwise.
pub fn canonical_literal(l: &Literal) -> Option<Literal> {
    if l.datatype().as_str() != vocab::RDF_XML_LITERAL {
        return None;
    }
    let form = ingest_form(l.value())?;
    Some(Literal::new_typed_literal(form, l.datatype().into_owned()))
}

/// `t` with each `rdf:XMLLiteral` it holds, in its object and in the objects of the
/// triple terms it nests, rewritten to its canonical spelling. Only an object holds a
/// literal.
pub fn canonical_term(t: Term) -> Term {
    match t {
        Term::Literal(l) => match canonical_literal(&l) {
            Some(c) => Term::Literal(c),
            None => Term::Literal(l),
        },
        Term::Triple(inner) => Term::Triple(Box::new(canonical_triple(*inner))),
        t => t,
    }
}

/// [`canonical_term`] of the object of a triple.
pub fn canonical_triple(mut t: Triple) -> Triple {
    if matches!(t.object, Term::Literal(_) | Term::Triple(_)) {
        t.object = canonical_term(t.object);
    }
    t
}

/// [`canonical_term`] of the object of a quad, which the loaders apply to each quad the
/// RDF/XML reader writes, since that reader writes `rdf:parseType="Literal"` content
/// with every namespace declaration in scope and the source's attribute order (item
/// 1743). The reader does not say which literals came from `rdf:parseType="Literal"`, so
/// an `rdf:datatype` spelling of the same XML value is rewritten too.
pub fn canonical_quad(mut q: Quad) -> Quad {
    if matches!(q.object, Term::Literal(_) | Term::Triple(_)) {
        q.object = canonical_term(q.object);
    }
    q
}

/// The characters of XML 1.0 (`Char`), which every string datatype's values consist of.
pub fn is_xml_char(c: char) -> bool {
    matches!(c, '\u{9}' | '\u{A}' | '\u{D}' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

pub fn xml_chars(s: &str) -> bool {
    s.chars().all(is_xml_char)
}

/// `NameStartChar` of XML 1.0 fifth edition.
fn is_name_start(c: char) -> bool {
    matches!(c, ':' | 'A'..='Z' | '_' | 'a'..='z' | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}'
        | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}'
        | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}'
        | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}'
        | '\u{10000}'..='\u{EFFFF}')
}

/// `NameChar` of XML 1.0 fifth edition.
pub fn is_name_char(c: char) -> bool {
    is_name_start(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// An XML `Name`, or with `colon` false an `NCName`.
pub fn name(s: &str, colon: bool) -> bool {
    let mut cs = s.chars();
    cs.next()
        .is_some_and(|c| is_name_start(c) && (colon || c != ':'))
        && cs.all(|c| is_name_char(c) && (colon || c != ':'))
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// What a vector of `T` holds at its peak while it grows by pushes to at most `n`
/// elements: a capacity of at most twice `n`, or the smallest capacity the standard
/// library allocates, and the old buffer beside the new one while it moves.
fn vec_scratch<T>(n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let size = std::mem::size_of::<T>();
    let least = if size == 1 { 8 } else { 4 };
    n.max(least).saturating_mul(3).saturating_mul(size)
}

/// The scratch of [`xml_content`]. Each element opened holds an entry of the open
/// list, and each attribute, which an `=` follows, holds at most an entry of the tag's
/// attributes, of its two sets of names and of the namespace tables, with its value
/// copied once and a duplicate copy that is dropped.
fn xml_content_scratch(s: &str) -> usize {
    let tags = s.bytes().filter(|b| *b == b'<').count();
    let attributes = s.bytes().filter(|b| *b == b'=').count();
    if tags == 0 && attributes == 0 {
        return 0;
    }
    use std::mem::size_of;
    // one more entry than the attributes, for a node that splits while it takes the last
    let entries = attributes.saturating_add(1);
    let open = vec_scratch::<(&str, usize)>(tags);
    let tag = vec_scratch::<(&str, &str)>(attributes)
        .saturating_add(btree_set_bytes::<&str>(entries))
        .saturating_add(btree_set_bytes::<(Option<usize>, &str)>(entries));
    // an `Rc` allocates its two counts beside its value
    let rc = size_of::<usize>()
        .saturating_mul(2)
        .saturating_add(size_of::<Cow<'_, str>>());
    let namespaces = btree_map_bytes::<&str, XmlNamespace<'_>>(entries)
        .saturating_add(btree_map_bytes::<Rc<Cow<'_, str>>, usize>(entries))
        .saturating_add(rc.saturating_mul(attributes))
        .saturating_add(vec_scratch::<(&str, Option<XmlNamespace<'_>>)>(attributes))
        .saturating_add(s.len().saturating_mul(2));
    open.saturating_add(tag).saturating_add(namespaces)
}

/// Whether `s`, which [`xml_content`] accepts, is already its own exclusive canonical
/// form (Exclusive XML Canonicalization 1.0, with comments and an empty
/// InclusiveNamespaces PrefixList), which RDF Concepts 2004 §5.1 makes the lexical form of
/// an XML value. It reads `s` without building the form, so [`xml_literal_value`] takes
/// such a literal as its own value without allocating.
///
/// Canonical XML 1.0 §§1.1, 2.2 and 2.3 and exclusive canonicalization §3 give the
/// form. Line breaks are normalized, so no carriage return appears literally. Text
/// escapes `&`, `<`, `>` and carriage return as `&amp;`, `&lt;`, `&gt;` and `&#xD;` and
/// writes every other character itself, so CDATA sections and other references are
/// not canonical. A start tag writes one space before each namespace declaration and
/// attribute, `="`, the escaped value and `"`, with no other whitespace, and an empty
/// element is a start and end tag pair. An attribute value escapes `&`, `<`, `"`, tab,
/// line feed and carriage return as `&amp;`, `&lt;`, `&quot;`, `&#x9;`, `&#xA;` and
/// `&#xD;`. Namespace declarations come first, the default first and then by prefix,
/// followed by the attributes by namespace URI and then local name. A declaration
/// appears only on an element that visibly uses its prefix (by its own name, or by an
/// attribute's name for a prefix) and only when the nearest ancestor that uses the
/// prefix does not have it with the same value, and `xmlns:xml` never appears. A
/// processing instruction is its target, then a space and its data only when the data
/// is not empty, without leading whitespace.
pub fn xml_canonical(s: &str) -> bool {
    if s.contains('\r') {
        return false;
    }
    let mut open: Vec<(&str, usize)> = Vec::new();
    let mut scope = CanonicalScope::default();
    let mut rest = s;
    while let Some(i) = rest.find(['<', '&', '>']) {
        rest = &rest[i..];
        if rest.starts_with('>') {
            return false;
        }
        if let Some(r) = rest.strip_prefix('&') {
            let Some(end) = r.find(';') else {
                return false;
            };
            if !matches!(&r[..end], "amp" | "lt" | "gt" | "#xD") {
                return false;
            }
            rest = &r[end + 1..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            let Some(end) = r.find("-->") else {
                return false;
            };
            rest = &r[end + 3..];
        } else if rest.starts_with("<![CDATA[") {
            return false;
        } else if let Some(r) = rest.strip_prefix("<?") {
            let Some(end) = r.find("?>") else {
                return false;
            };
            let body = &r[..end];
            let target = body.find([' ', '\t', '\n']).unwrap_or(body.len());
            let data = &body[target..];
            if !data.is_empty() {
                let Some(text) = data.strip_prefix(' ') else {
                    return false;
                };
                if text.is_empty() || text.starts_with([' ', '\t', '\n']) {
                    return false;
                }
            }
            rest = &r[end + 2..];
        } else if let Some(r) = rest.strip_prefix("</") {
            let Some(end) = r.find('>') else {
                return false;
            };
            let Some((opened, checkpoint)) = open.pop() else {
                return false;
            };
            if &r[..end] != opened {
                return false;
            }
            scope.restore(checkpoint);
            rest = &r[end + 1..];
        } else {
            let Some((name, checkpoint, after)) = canonical_start_tag(&rest[1..], &mut scope)
            else {
                return false;
            };
            open.push((name, checkpoint));
            rest = after;
        }
    }
    open.is_empty()
}

/// The namespace bindings in effect in canonical content, by prefix with `""` for the
/// default namespace, with their decoded values. In canonical content every
/// declaration is on an element that uses it, so the bindings in scope are those the
/// nearest using ancestors rendered.
#[derive(Default)]
struct CanonicalScope<'a> {
    bindings: BTreeMap<&'a str, Cow<'a, str>>,
    undo: Vec<(&'a str, Option<Cow<'a, str>>)>,
}

impl<'a> CanonicalScope<'a> {
    fn uri(&self, prefix: &str) -> Option<&str> {
        if prefix == "xml" {
            return Some(XML_NAMESPACE);
        }
        self.bindings.get(prefix).map(|v| v.as_ref())
    }

    fn restore(&mut self, checkpoint: usize) {
        while self.undo.len() > checkpoint {
            let (prefix, previous) = self.undo.pop().expect("canonical undo entry");
            match previous {
                Some(v) => {
                    self.bindings.insert(prefix, v);
                }
                None => {
                    self.bindings.remove(prefix);
                }
            }
        }
    }
}

/// An attribute value written as canonical XML writes it: `"`-delimited by the
/// caller, with `&`, `<`, `"`, tab, line feed and carriage return as references.
fn canonical_attribute_value(v: &str) -> bool {
    if v.contains(['\t', '\n', '<', '"']) {
        return false;
    }
    let mut rest = v;
    while let Some(i) = rest.find('&') {
        let r = &rest[i + 1..];
        let Some(end) = r.find(';') else {
            return false;
        };
        if !matches!(&r[..end], "amp" | "lt" | "quot" | "#x9" | "#xA" | "#xD") {
            return false;
        }
        rest = &r[end + 1..];
    }
    true
}

/// A canonical start tag after its `<`, entered into `scope`: its name, the scope's
/// checkpoint before it and the text after its `>`.
fn canonical_start_tag<'a>(
    r: &'a str,
    scope: &mut CanonicalScope<'a>,
) -> Option<(&'a str, usize, &'a str)> {
    let end_name = r.find(|c: char| !is_name_char(c)).unwrap_or(r.len());
    let name = &r[..end_name];
    let mut rest = &r[end_name..];
    let mut attributes: Vec<(&str, &str)> = Vec::new();
    let after = loop {
        if let Some(after) = rest.strip_prefix('>') {
            break after;
        }
        // one space, never other whitespace, an empty-element tag or `=` padding
        rest = rest.strip_prefix(' ')?;
        let end = rest.find(|c: char| !is_name_char(c)).unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        let attribute = &rest[..end];
        let body = rest[end..].strip_prefix("=\"")?;
        let close = body.find('"')?;
        let value = &body[..close];
        if !canonical_attribute_value(value) {
            return None;
        }
        attributes.push((attribute, value));
        rest = &body[close + 1..];
    };
    let (element_prefix, _) = xml_qname(name)?;
    fn declaration(a: &str) -> Option<&str> {
        if a == "xmlns" {
            Some("")
        } else {
            a.strip_prefix("xmlns:")
        }
    }
    let split = attributes
        .iter()
        .position(|(a, _)| declaration(a).is_none())
        .unwrap_or(attributes.len());
    let (declarations, plain) = attributes.split_at(split);
    if plain.iter().any(|(a, _)| declaration(a).is_some()) {
        return None;
    }
    let checkpoint = scope.undo.len();
    // the prefixes the attributes use, found once per tag so that each declaration
    // looks its prefix up instead of scanning the attributes again
    let mut attribute_prefixes: Vec<&str> = Vec::new();
    if !declarations.is_empty() {
        attribute_prefixes.reserve_exact(plain.len());
        attribute_prefixes.extend(
            plain
                .iter()
                .filter_map(|(a, _)| a.split_once(':').map(|(p, _)| p)),
        );
        attribute_prefixes.sort_unstable();
    }
    let mut last: Option<&str> = None;
    for &(a, value) in declarations {
        let prefix = declaration(a)?;
        if last.is_some_and(|l| l >= prefix) || prefix == "xml" {
            return None;
        }
        last = Some(prefix);
        let used = if prefix.is_empty() {
            element_prefix.is_none()
        } else {
            element_prefix == Some(prefix) || attribute_prefixes.binary_search(&prefix).is_ok()
        };
        if !used {
            return None;
        }
        let value = xml_namespace_value(value)?;
        let in_effect = scope
            .bindings
            .get(prefix)
            .map(|v| v.as_ref())
            .or(prefix.is_empty().then_some(""));
        if in_effect == Some(value.as_ref()) {
            return None;
        }
        let previous = scope.bindings.insert(prefix, value);
        scope.undo.push((prefix, previous));
    }
    let mut last: Option<(&str, &str)> = None;
    for &(a, _) in plain {
        let (prefix, local) = xml_qname(a)?;
        let uri = match prefix {
            Some(p) => scope.uri(p)?,
            None => "",
        };
        if last.is_some_and(|l| l >= (uri, local)) {
            return None;
        }
        last = Some((uri, local));
    }
    Some((name, checkpoint, after))
}

/// Whether `s` is namespace-well-formed, self-contained XML content. Every such
/// spelling has an exclusive canonical form, which [`xml_literal_value`] computes, and
/// the lexical space of `rdf:XMLLiteral` holds the spellings that are their own
/// canonical form ([`lexical`]).
pub fn xml_content(s: &str) -> bool {
    xml_content_in(s, false)
}

/// [`xml_content`] for a spelling that has an XML value: Canonical XML 1.0 §2.1 and
/// Exclusive XML Canonicalization 1.0 §3 fail on a relative namespace URI, so a
/// spelling that declares one is lexically valid and keeps no comparable value.
fn xml_value_content(s: &str) -> bool {
    xml_content_in(s, true)
}

/// [`xml_content`], refusing relative namespace names when `absolute`.
fn xml_content_in(s: &str, absolute: bool) -> bool {
    let mut open: Vec<(&str, usize)> = Vec::new();
    let mut namespaces = XmlNamespaces {
        absolute,
        ..Default::default()
    };
    let mut rest = s;
    while let Some(i) = rest.find(['<', '&']) {
        if !xml_text(&rest[..i]) {
            return false;
        }
        rest = &rest[i..];
        if rest.starts_with('&') {
            let Some(end) = rest.find(';') else {
                return false;
            };
            if !reference(&rest[1..end]) {
                return false;
            }
            rest = &rest[end + 1..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            let Some(end) = r.find("-->") else {
                return false;
            };
            if r[..end].contains("--") || r[..end].ends_with('-') || !xml_chars(&r[..end]) {
                return false;
            }
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let Some(end) = r.find("]]>") else {
                return false;
            };
            if !xml_chars(&r[..end]) {
                return false;
            }
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<?") {
            let Some(end) = r.find("?>") else {
                return false;
            };
            let target = r[..end].split([' ', '\t', '\r', '\n']).next().unwrap_or("");
            if !name(target, false) || target.eq_ignore_ascii_case("xml") || !xml_chars(&r[..end]) {
                return false;
            }
            rest = &r[end + 2..];
        } else if let Some(r) = rest.strip_prefix("</") {
            let Some(end) = r.find('>') else {
                return false;
            };
            let n = r[..end].trim_end_matches([' ', '\t', '\r', '\n']);
            let Some((opened, checkpoint)) = open.pop() else {
                return false;
            };
            if opened != n {
                return false;
            }
            namespaces.restore(checkpoint);
            rest = &r[end + 1..];
        } else {
            let r = &rest[1..];
            let Some(tag) = start_tag(r) else {
                return false;
            };
            let Some(checkpoint) = namespaces.enter(&tag) else {
                return false;
            };
            if tag.empty {
                namespaces.restore(checkpoint);
            } else {
                open.push((tag.name, checkpoint));
            }
            rest = tag.after;
        }
    }
    open.is_empty() && xml_text(rest)
}

/// Character data: XML characters without `]]>`.
fn xml_text(s: &str) -> bool {
    xml_chars(s) && !s.contains("]]>")
}

/// The body of a reference `&…;`: a character reference or one of the five entities
/// XML predefines, since a fragment has no document type to declare others.
fn reference(body: &str) -> bool {
    reference_character(body).is_some()
}

/// The existing self-contained reference vocabulary, also used when normalizing
/// namespace declarations. Character references are not whitespace-normalized.
fn reference_character(body: &str) -> Option<char> {
    if let Some(h) = body.strip_prefix("#x") {
        if h.is_empty() || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return u32::from_str_radix(h, 16)
            .ok()
            .and_then(char::from_u32)
            .filter(|c| is_xml_char(*c));
    }
    if let Some(d) = body.strip_prefix('#') {
        if !digits(d) {
            return None;
        }
        return d
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .filter(|c| is_xml_char(*c));
    }
    match body {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => None,
    }
}

const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

/// A QName has one optional colon, with an NCName on both sides.
fn xml_qname(s: &str) -> Option<(Option<&str>, &str)> {
    match s.split_once(':') {
        Some((prefix, local)) if name(prefix, false) && name(local, false) => {
            Some((Some(prefix), local))
        }
        None if name(s, false) => Some((None, s)),
        _ => None,
    }
}

/// XML 1.0 line-ending and CDATA attribute-value normalization, without collapsing
/// spaces or applying literal-whitespace normalization to referenced characters.
#[doc(hidden)]
pub fn xml_namespace_value(s: &str) -> Option<Cow<'_, str>> {
    if !s.contains(['&', '\t', '\r', '\n']) {
        return Some(Cow::Borrowed(s));
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '&' => {
                let end = rest.find(';')?;
                out.push(reference_character(&rest[..end])?);
                rest = &rest[end + 1..];
            }
            '\r' => {
                rest = rest.strip_prefix('\n').unwrap_or(rest);
                out.push(' ');
            }
            '\t' | '\n' => out.push(' '),
            _ => out.push(c),
        }
    }
    Some(Cow::Owned(out))
}

struct XmlNamespace<'a> {
    id: usize,
    value: Rc<Cow<'a, str>>,
}

/// Only declarations introduced by active elements are retained. A checkpoint is
/// an undo-stack position, not a copy of the inherited namespace map. URI aliases
/// share a local identity so attributes do not repeatedly compare long URI text.
#[derive(Default)]
struct XmlNamespaces<'a> {
    bindings: BTreeMap<&'a str, XmlNamespace<'a>>,
    values: BTreeMap<Rc<Cow<'a, str>>, usize>,
    undo: Vec<(&'a str, Option<XmlNamespace<'a>>)>,
    next_id: usize,
    /// refuse a nonempty namespace name that is a relative URI reference
    absolute: bool,
}

impl<'a> XmlNamespaces<'a> {
    fn declare(&mut self, prefix: &'a str, value: Cow<'a, str>) -> Option<()> {
        // Namespace names are URI references, not the wider IRI language. Parse
        // the borrowed normalized spelling without resolving or rewriting it.
        if !value.is_empty() && (!value.is_ascii() || oxiri::IriRef::parse(value.as_ref()).is_err())
        {
            return None;
        }
        if self.absolute && !value.is_empty() && oxiri::Iri::parse(value.as_ref()).is_err() {
            return None;
        }
        if prefix == "xmlns" || value == XMLNS_NAMESPACE {
            return None;
        }
        if prefix == "xml" {
            return (value == XML_NAMESPACE).then_some(());
        }
        if value == XML_NAMESPACE || (!prefix.is_empty() && value.is_empty()) {
            return None;
        }
        let namespace = if let Some((value, &id)) = self.values.get_key_value(&value) {
            XmlNamespace {
                id,
                value: Rc::clone(value),
            }
        } else {
            // Each new id consumes a nonempty declaration in the input, so an
            // addressable str cannot contain enough declarations to overflow it.
            self.next_id += 1;
            let value = Rc::new(value);
            self.values.insert(Rc::clone(&value), self.next_id);
            XmlNamespace {
                id: self.next_id,
                value,
            }
        };
        let previous = self.bindings.insert(prefix, namespace);
        self.undo.push((prefix, previous));
        Some(())
    }

    fn uri_id(&self, prefix: &str) -> Option<usize> {
        if prefix == "xml" {
            Some(0)
        } else {
            self.bindings.get(prefix).map(|namespace| namespace.id)
        }
    }

    fn enter(&mut self, tag: &XmlStartTag<'a>) -> Option<usize> {
        let checkpoint = self.undo.len();
        for &(attribute, value) in &tag.attributes {
            match xml_qname(attribute)? {
                (None, "xmlns") => self.declare("", xml_namespace_value(value)?)?,
                (Some("xmlns"), prefix) => self.declare(prefix, xml_namespace_value(value)?)?,
                _ => {}
            }
        }
        if let (Some(prefix), _) = xml_qname(tag.name)? {
            if prefix == "xmlns" {
                return None;
            }
            self.uri_id(prefix)?;
        }
        let mut expanded = BTreeSet::new();
        for &(attribute, _) in &tag.attributes {
            let (prefix, local) = xml_qname(attribute)?;
            if attribute == "xmlns" || prefix == Some("xmlns") {
                continue;
            }
            // The default namespace never applies to unprefixed attributes.
            let uri = match prefix {
                Some(prefix) => Some(self.uri_id(prefix)?),
                None => None,
            };
            if !expanded.insert((uri, local)) {
                return None;
            }
        }
        Some(checkpoint)
    }

    fn restore(&mut self, checkpoint: usize) {
        while self.undo.len() > checkpoint {
            let (prefix, previous) = self.undo.pop().expect("namespace undo entry");
            let current = self
                .bindings
                .remove(prefix)
                .expect("active namespace binding");
            if let Some(previous) = previous {
                self.bindings.insert(prefix, previous);
            }
            // The table and this removed binding are the final two owners when
            // no active or shadowed declaration still needs the URI.
            if Rc::strong_count(&current.value) == 2 {
                self.values.remove(current.value.as_ref());
            }
        }
    }
}

struct XmlStartTag<'a> {
    name: &'a str,
    attributes: Vec<(&'a str, &'a str)>,
    after: &'a str,
    empty: bool,
}

/// A start tag after its `<`: its name, the text after its `>` and whether it is an
/// empty-element tag.
fn start_tag(r: &str) -> Option<XmlStartTag<'_>> {
    let end_name = r.find(|c: char| !is_name_char(c)).unwrap_or(r.len());
    let n = &r[..end_name];
    xml_qname(n)?;
    let mut rest = &r[end_name..];
    let mut seen = BTreeSet::new();
    let mut attributes = Vec::new();
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t', '\r', '\n']);
        let spaced = trimmed.len() < rest.len();
        rest = trimmed;
        if let Some(after) = rest.strip_prefix("/>") {
            return Some(XmlStartTag {
                name: n,
                attributes,
                after,
                empty: true,
            });
        }
        if let Some(after) = rest.strip_prefix('>') {
            return Some(XmlStartTag {
                name: n,
                attributes,
                after,
                empty: false,
            });
        }
        if !spaced {
            return None;
        }
        let end_attr = rest.find(|c: char| !is_name_char(c)).unwrap_or(rest.len());
        let attr = &rest[..end_attr];
        xml_qname(attr)?;
        if !seen.insert(attr) {
            return None;
        }
        rest = rest[end_attr..].trim_start_matches([' ', '\t', '\r', '\n']);
        rest = rest
            .strip_prefix('=')?
            .trim_start_matches([' ', '\t', '\r', '\n']);
        let q = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let body = &rest[1..];
        let close = body.find(q)?;
        let value = &body[..close];
        if value.contains('<') || !xml_chars(value) {
            return None;
        }
        let mut v = value;
        while let Some(i) = v.find('&') {
            let end = v[i..].find(';')? + i;
            if !reference(&v[i + 1..end]) {
                return None;
            }
            v = &v[end + 1..];
        }
        attributes.push((attr, value));
        rest = &body[close + 1..];
    }
}

/// How many times its spelling's bytes, plus [`XML_CANONICAL_SLACK`], an XML literal's
/// canonical form may take. A declaration made once on an ancestor is written again on
/// each descendant that uses it, so the form can be longer than the spelling, and a
/// literal past the bound keeps no value the classifiers compare.
pub const XML_CANONICAL_GROWTH: usize = 4;
/// The bytes every canonical form may take beyond [`XML_CANONICAL_GROWTH`] times its
/// spelling.
pub const XML_CANONICAL_SLACK: usize = 1024;

/// The most bytes the canonical form of `s` may take.
pub fn xml_canonical_cap(s: &str) -> usize {
    s.len()
        .saturating_mul(XML_CANONICAL_GROWTH)
        .saturating_add(XML_CANONICAL_SLACK)
}

/// The XML value of the `rdf:XMLLiteral` spelling `s`, as its exclusive canonical form
/// (item 663): `s` itself when it is canonical, else the form that
/// Exclusive XML Canonicalization 1.0 with comments and an empty InclusiveNamespaces
/// PrefixList writes, or `None` when `s` is outside the lexical space or its form passes
/// [`xml_canonical_cap`], or when it declares a relative namespace URI, on which
/// canonicalization fails (Canonical XML 1.0 §2.1, Exclusive XML Canonicalization 1.0
/// §3). Two spellings are the same value exactly when their forms are equal.
///
/// ```
/// use sparkles_ontology::xml_literal::xml_literal_value;
/// let a = xml_literal_value("<a  y='2' x=\"1\"/>").unwrap();
/// assert_eq!(a, "<a x=\"1\" y=\"2\"></a>");
/// assert_eq!(xml_literal_value("<a x=\"1\" y=\"2\"></a>").unwrap(), a);
/// ```
pub fn xml_literal_value(s: &str) -> Option<Cow<'_, str>> {
    if !xml_value_content(s) {
        return None;
    }
    if xml_canonical(s) {
        return Some(Cow::Borrowed(s));
    }
    xml_canonicalize(s, xml_canonical_cap(s)).map(Cow::Owned)
}

/// An upper bound on the heap bytes that [`xml_literal_value`] and [`ingest_form`] hold
/// at once, with the namespace check, found without allocating: the form up to its cap, the decoded
/// values of the declarations and attributes, the scope's entries and one tag's sorted
/// attributes.
pub fn xml_value_scratch(s: &str) -> usize {
    let tags = s.bytes().filter(|b| *b == b'<').count();
    let attributes = s.bytes().filter(|b| *b == b'=').count();
    let entries = attributes.saturating_add(1);
    xml_content_scratch(s)
        .saturating_add(xml_canonical_cap(s).saturating_mul(2))
        .saturating_add(vec_scratch::<(&str, usize, usize)>(tags))
        .saturating_add(btree_map_bytes::<&str, Cow<'_, str>>(entries).saturating_mul(2))
        .saturating_add(vec_scratch::<(&str, Option<Cow<'_, str>>)>(attributes).saturating_mul(2))
        .saturating_add(vec_scratch::<(&str, &str, Cow<'_, str>)>(attributes))
        // the recognizer's attribute prefixes of one tag and the canonicalizer's used
        // prefixes of one tag
        .saturating_add(vec_scratch::<&str>(entries).saturating_mul(2))
        .saturating_add(s.len().saturating_mul(4))
}

/// The bindings of a canonicalization: by prefix, with `""` for the default namespace,
/// with their decoded values and an undo log, for those in scope and for those the
/// nearest using ancestors rendered.
#[derive(Default)]
struct Bindings<'a> {
    map: BTreeMap<&'a str, Cow<'a, str>>,
    undo: Vec<(&'a str, Option<Cow<'a, str>>)>,
}

impl<'a> Bindings<'a> {
    fn set(&mut self, prefix: &'a str, value: Cow<'a, str>) {
        let previous = self.map.insert(prefix, value);
        self.undo.push((prefix, previous));
    }
    fn get(&self, prefix: &str) -> Option<&str> {
        self.map.get(prefix).map(|v| v.as_ref())
    }
    fn restore(&mut self, checkpoint: usize) {
        while self.undo.len() > checkpoint {
            let (prefix, previous) = self.undo.pop().expect("binding undo entry");
            match previous {
                Some(v) => {
                    self.map.insert(prefix, v);
                }
                None => {
                    self.map.remove(prefix);
                }
            }
        }
    }
}

/// Writes `c` as canonical text does.
fn push_text_char(out: &mut String, c: char) {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '\r' => out.push_str("&#xD;"),
        c => out.push(c),
    }
}

/// Writes `v`, a decoded attribute value, as a canonical attribute value does.
fn push_attribute_value(out: &mut String, v: &str) {
    for c in v.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

/// Writes `raw` with its line breaks normalized to line feeds, for the content of
/// comments and processing instructions, which canonical XML writes as they are.
fn push_normalized(out: &mut String, raw: &str) {
    let mut rest = raw;
    while let Some(i) = rest.find('\r') {
        out.push_str(&rest[..i]);
        out.push('\n');
        rest = &rest[i + 1..];
        rest = rest.strip_prefix('\n').unwrap_or(rest);
    }
    out.push_str(rest);
}

/// Writes character data `raw`, with references decoded and line breaks normalized,
/// escaped as canonical text. `references` is false inside a CDATA section.
fn push_character_data(out: &mut String, raw: &str, references: bool) -> Option<()> {
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '\r' => {
                rest = rest.strip_prefix('\n').unwrap_or(rest);
                out.push('\n');
            }
            '&' if references => {
                let end = rest.find(';')?;
                push_text_char(out, reference_character(&rest[..end])?);
                rest = &rest[end + 1..];
            }
            c => push_text_char(out, c),
        }
    }
    Some(())
}

/// The exclusive canonical form of `s`, which [`xml_content`] accepts, or `None` when
/// the form passes `cap` bytes.
fn xml_canonicalize(s: &str, cap: usize) -> Option<String> {
    let mut out = String::with_capacity(s.len().min(cap));
    let mut scope = Bindings::default();
    let mut rendered = Bindings::default();
    let mut open: Vec<(&str, usize, usize)> = Vec::new();
    let mut rest = s;
    loop {
        if out.len() > cap {
            return None;
        }
        let i = rest.find('<').unwrap_or(rest.len());
        push_character_data(&mut out, &rest[..i], true)?;
        rest = &rest[i..];
        if rest.is_empty() {
            break;
        }
        if let Some(r) = rest.strip_prefix("<!--") {
            let end = r.find("-->")?;
            out.push_str("<!--");
            push_normalized(&mut out, &r[..end]);
            out.push_str("-->");
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let end = r.find("]]>")?;
            push_character_data(&mut out, &r[..end], false)?;
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<?") {
            let end = r.find("?>")?;
            let body = &r[..end];
            let t = body.find([' ', '\t', '\r', '\n']).unwrap_or(body.len());
            let data = body[t..].trim_start_matches([' ', '\t', '\r', '\n']);
            out.push_str("<?");
            out.push_str(&body[..t]);
            if !data.is_empty() {
                out.push(' ');
                push_normalized(&mut out, data);
            }
            out.push_str("?>");
            rest = &r[end + 2..];
        } else if let Some(r) = rest.strip_prefix("</") {
            let end = r.find('>')?;
            let (name, in_scope, was_rendered) = open.pop()?;
            out.push_str("</");
            out.push_str(name);
            out.push('>');
            scope.restore(in_scope);
            rendered.restore(was_rendered);
            rest = &r[end + 1..];
        } else {
            let tag = start_tag(&rest[1..])?;
            let checkpoints = (scope.undo.len(), rendered.undo.len());
            let mut plain: Vec<(&str, &str, Cow<'_, str>)> = Vec::new();
            for &(attribute, value) in &tag.attributes {
                let value = xml_namespace_value(value)?;
                match xml_qname(attribute)? {
                    (None, "xmlns") => scope.set("", value),
                    (Some("xmlns"), "xml") => {}
                    (Some("xmlns"), prefix) => scope.set(prefix, value),
                    _ => plain.push((attribute, "", value)),
                }
            }
            let (element_prefix, _) = xml_qname(tag.name)?;
            // the implicit `xml` prefix is never declared, on an element as on an attribute
            let mut used: Vec<&str> = Vec::with_capacity(plain.len() + 1);
            if element_prefix != Some("xml") {
                used.push(element_prefix.unwrap_or(""));
            }
            for (attribute, uri, _) in &mut plain {
                if let (Some(p), _) = xml_qname(attribute)? {
                    *uri = if p == "xml" {
                        XML_NAMESPACE
                    } else {
                        scope.get(p)?
                    };
                    if p != "xml" {
                        used.push(p);
                    }
                }
            }
            used.sort_unstable();
            used.dedup();
            out.push('<');
            out.push_str(tag.name);
            for p in used {
                let value: Cow<'_, str> = match scope.map.get(p) {
                    Some(v) => v.clone(),
                    None if p.is_empty() => Cow::Borrowed(""),
                    None => return None,
                };
                let in_effect = rendered.get(p).unwrap_or("");
                if in_effect == value.as_ref() && (rendered.get(p).is_some() || p.is_empty()) {
                    continue;
                }
                out.push_str(if p.is_empty() { " xmlns" } else { " xmlns:" });
                out.push_str(p);
                out.push_str("=\"");
                push_attribute_value(&mut out, &value);
                out.push('"');
                rendered.set(p, value);
            }
            fn local(a: &str) -> &str {
                a.split_once(':').map_or(a, |(_, l)| l)
            }
            plain.sort_by(|a, b| (a.1, local(a.0)).cmp(&(b.1, local(b.0))));
            for (attribute, _, value) in &plain {
                out.push(' ');
                out.push_str(attribute);
                out.push_str("=\"");
                push_attribute_value(&mut out, value);
                out.push('"');
            }
            out.push('>');
            if tag.empty {
                out.push_str("</");
                out.push_str(tag.name);
                out.push('>');
                scope.restore(checkpoints.0);
                rendered.restore(checkpoints.1);
            } else {
                open.push((tag.name, checkpoints.0, checkpoints.1));
            }
            rest = tag.after;
        }
    }
    (out.len() <= cap).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxrdf::{GraphName, NamedNode};

    const XHTML: &str = "http://www.w3.org/1999/xhtml";

    fn xml(s: &str) -> Literal {
        Literal::new_typed_literal(s, NamedNode::new_unchecked(vocab::RDF_XML_LITERAL))
    }

    fn quad(object: impl Into<Term>) -> Quad {
        Quad::new(
            NamedNode::new_unchecked("urn:s"),
            NamedNode::new_unchecked("urn:p"),
            object,
            GraphName::DefaultGraph,
        )
    }

    #[test]
    fn the_lexical_space_holds_only_canonical_content() {
        for s in [
            "",
            "text",
            "<a></a>",
            "<a x=\"1\" y=\"2\"></a>",
            "<p:a xmlns:p=\"urn:p\"></p:a>",
            "a &amp; b &lt; c &gt; d",
        ] {
            assert!(lexical(s), "{s:?}");
            assert_eq!(xml_literal_value(s).as_deref(), Some(s));
            assert_eq!(ingest_form(s), None, "{s:?}");
        }
        for s in [
            "<a/>",
            "<a y=\"2\" x=\"1\"></a>",
            "<a x='1'></a>",
            "<a  x=\"1\"></a>",
            "<a xmlns:p=\"urn:p\"></a>",
            "<![CDATA[x]]>",
            "a &#x61;",
            "a > b",
        ] {
            assert!(xml_content(s), "{s:?}");
            assert!(!lexical(s), "{s:?}");
            let form = ingest_form(s).expect("a canonical form");
            assert!(lexical(&form), "{form:?}");
            assert_eq!(xml_literal_value(s).as_deref(), Some(form.as_str()));
        }
        // content that is not namespace-well-formed is outside the space and kept
        for s in ["<a>", "<p:a></p:a>", "<a x='1' x='2'></a>"] {
            assert!(!lexical(s), "{s:?}");
            assert_eq!(ingest_form(s), None, "{s:?}");
        }
    }

    // the content the RDF/XML reader writes for `rdf:parseType="Literal"`: every
    // namespace in scope on each top-level element, in the source's attribute order
    #[test]
    fn reader_spellings_take_their_canonical_form() {
        let reader = format!(
            "<img xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns=\"{XHTML}\" \
             title=\"Venn\" src=\"vn.png\" alt=\"Venn diagram\"/> and <b xmlns=\"{XHTML}\" \
             xmlns:ex=\"urn:ex\">bold</b>"
        );
        let canonical = format!(
            "<img xmlns=\"{XHTML}\" alt=\"Venn diagram\" src=\"vn.png\" title=\"Venn\"></img> \
             and <b xmlns=\"{XHTML}\">bold</b>"
        );
        assert!(!lexical(&reader));
        assert_eq!(ingest_form(&reader).as_deref(), Some(canonical.as_str()));
        let q = canonical_quad(quad(xml(&reader)));
        assert_eq!(q.object, Term::Literal(xml(&canonical)));
        assert!(lexical(&canonical));
        // a relative namespace name is kept, with the rest made canonical
        assert_eq!(
            ingest_form("<a  xmlns='rel' y='2' x='1'/>").as_deref(),
            Some("<a xmlns=\"rel\" x=\"1\" y=\"2\"></a>")
        );
    }

    #[test]
    fn canonical_quad_leaves_other_terms_alone() {
        let plain = Literal::new_simple_literal("<a/>");
        assert_eq!(
            canonical_quad(quad(plain.clone())).object,
            Term::Literal(plain)
        );
        let html = Literal::new_typed_literal(
            "<a/>",
            NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#HTML"),
        );
        assert_eq!(
            canonical_quad(quad(html.clone())).object,
            Term::Literal(html)
        );
        let iri = NamedNode::new_unchecked("urn:o");
        assert_eq!(
            canonical_quad(quad(iri.clone())).object,
            Term::NamedNode(iri)
        );
        let bad = xml("<a>");
        assert_eq!(canonical_quad(quad(bad.clone())).object, Term::Literal(bad));
        // the object of a triple term is rewritten too
        let inner = Triple::new(
            NamedNode::new_unchecked("urn:a"),
            NamedNode::new_unchecked("urn:b"),
            xml("<c/>"),
        );
        let q = canonical_quad(quad(Term::Triple(Box::new(inner))));
        let Term::Triple(t) = q.object else {
            panic!("a triple term");
        };
        assert_eq!(t.object, Term::Literal(xml("<c></c>")));
    }

    #[test]
    fn a_form_past_its_cap_keeps_its_spelling() {
        let mut s = String::from("<a xmlns:p='urn:a-rather-long-namespace-name-to-repeat'>");
        for _ in 0..2000 {
            s.push_str("<p:b/>");
        }
        s.push_str("</a>");
        assert!(xml_content(&s));
        assert_eq!(ingest_form(&s), None);
        assert!(!lexical(&s));
        assert!(xml_value_scratch(&s) >= xml_canonical_cap(&s));
    }
}
