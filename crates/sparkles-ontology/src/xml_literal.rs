//! The lexical space and value space of `rdf:XMLLiteral` (RDF Concepts 2004 §5.1), which
//! OWL 2 §4.8 takes (items 663 and 1743).
//!
//! The lexical space holds only namespace-well-formed, self-contained XML content that
//! is already in exclusive canonical form (Exclusive XML Canonicalization 1.0 with
//! comments and an empty InclusiveNamespaces PrefixList) and whose namespace names are
//! absolute URIs. The RDF/XML reader, patched in `vendor/oxrdfxml`, writes the content of
//! `rdf:parseType="Literal"` in that form from the events it reads (RDF/XML Syntax 2004
//! §7.2.17). Every other literal keeps the spelling its document writes, an `rdf:datatype`
//! literal in RDF/XML among them, and a noncanonical one is ill-typed.
//!
//! ```
//! use sparkles_ontology::xml_literal::{lexical, xml_literal_value};
//! assert!(lexical("<a x=\"1\" y=\"2\"></a>"));
//! assert!(!lexical("<a y='2' x='1'/>"));
//! assert_eq!(xml_literal_value("<a y='2' x='1'/>").unwrap(), "<a x=\"1\" y=\"2\"></a>");
//! ```

use sparkles_budget::sizes::{btree_map_bytes, btree_set_bytes};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

mod uri;
mod work;

use self::uri::namespace_uri;
use self::work::{CHUNK, Controlled, KeyMap, ParseError::Invalid, ParseResult, Uncontrolled, Work};

const XML_SPACE: &[char] = &[' ', '\t', '\r', '\n'];

/// Whether `s` is in the lexical space of `rdf:XMLLiteral`: namespace-well-formed,
/// self-contained XML content that is its own exclusive canonical form (RDF Concepts
/// 2004 §5.1). Canonical XML 1.0 §2.1 and Exclusive XML Canonicalization 1.0 §3 fail on
/// a relative namespace URI, so content that declares one has no canonical form and is
/// outside the space, as [`xml_literal_value`] gives it no value.
pub fn lexical(s: &str) -> bool {
    recognize(s, &mut Uncontrolled).is_ok()
}

/// Checks the strict lexical space of `rdf:XMLLiteral` with cooperative work polls.
///
/// The callback runs on entry and periodically during both recognition passes. It
/// receives units for the work completed since the previous poll, including rescans,
/// key comparisons and namespace scope operations. Each batch is at most 1,024 units.
/// Allocation, buffer migration and cleanup use the ordinary allocator and collections.
/// Invalid XML returns `Ok(false)`. A callback error is returned directly.
pub fn lexical_checked<E>(
    s: &str,
    work: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<bool, E> {
    let mut work = Controlled::new(work)?;
    let result = recognize(s, &mut work);
    Ok(work.finish(result)?.is_some())
}

fn recognize<W: Work>(s: &str, work: &mut W) -> ParseResult<(), W> {
    content(s, true, work)?;
    canonical(s, work)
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

#[derive(Default)]
struct Delimiters {
    tags: usize,
    attributes: usize,
}

fn delimiters<W: Work>(s: &str, work: &mut W) -> ParseResult<Delimiters, W> {
    let mut counts = Delimiters::default();
    for chunk in s.as_bytes().chunks(CHUNK) {
        for &byte in chunk {
            counts.tags += usize::from(byte == b'<');
            counts.attributes += usize::from(byte == b'=');
        }
        work.step(chunk.len())?;
    }
    Ok(counts)
}

/// Each open element holds a stack entry. Each attribute can occupy an entry in the
/// tag's attribute list, both name sets, and the tables for namespace declarations.
fn content_scratch(len: usize, counts: &Delimiters, controlled: bool) -> usize {
    let Delimiters { tags, attributes } = *counts;
    if tags == 0 && attributes == 0 {
        return 0;
    }
    use std::mem::size_of;
    // One more entry than the attributes allows a node split at the last insertion.
    let entries = attributes.saturating_add(1);
    let open = vec_scratch::<(&str, usize)>(tags);
    let tag = vec_scratch::<(&str, &str)>(attributes).saturating_add(if controlled {
        checked_map_bytes::<&str, ()>(entries)
            .saturating_add(checked_map_bytes::<(Option<usize>, &str), ()>(entries))
    } else {
        btree_set_bytes::<&str>(entries)
            .saturating_add(btree_set_bytes::<(Option<usize>, &str)>(entries))
    });
    let tables = if controlled {
        checked_map_bytes::<&str, XmlNamespace<'_>>(entries)
            .saturating_add(checked_map_bytes::<Rc<Cow<'_, str>>, usize>(entries))
    } else {
        btree_map_bytes::<&str, XmlNamespace<'_>>(entries)
            .saturating_add(btree_map_bytes::<Rc<Cow<'_, str>>, usize>(entries))
    };
    // An Rc allocates two counts beside its value. The normalized URI strings can
    // hold the input's bytes once, plus one incoming value while aliasing is checked.
    let rc = size_of::<usize>()
        .saturating_mul(2)
        .saturating_add(size_of::<Cow<'_, str>>());
    let namespaces = tables
        .saturating_add(rc.saturating_mul(attributes))
        .saturating_add(vec_scratch::<(&str, Option<XmlNamespace<'_>>)>(attributes))
        .saturating_add(len.saturating_mul(2));
    open.saturating_add(tag).saturating_add(namespaces)
}

fn checked_map_bytes<K, V>(entries: usize) -> usize {
    btree_map_bytes::<(u64, usize), (K, V)>(entries)
}

/// Bounds heap scratch for [`lexical_checked`] without allocating. The content and
/// canonical passes run sequentially, so the larger bound covers both. Count both
/// delimiters in one scan with the same callback protocol as recognition.
pub fn lexical_scratch_checked<E>(
    s: &str,
    work: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<usize, E> {
    let mut work = Controlled::new(work)?;
    let result = delimiters(s, &mut work);
    let counts = work
        .finish(result)?
        .expect("delimiter counting cannot reject a spelling");
    if counts.tags == 0 {
        return Ok(0);
    }
    let attributes = counts.attributes;
    let canonical = vec_scratch::<(&str, usize)>(counts.tags)
        .saturating_add(vec_scratch::<&str>(attributes))
        .saturating_add(checked_map_bytes::<&str, CanonicalBinding<'_>>(
            attributes.saturating_add(1),
        ))
        .saturating_add(vec_scratch::<(&str, Option<CanonicalBinding<'_>>)>(
            attributes,
        ))
        .saturating_add(vec_scratch::<bool>(attributes))
        .saturating_add(s.len());
    Ok(content_scratch(s.len(), &counts, true).max(canonical))
}

/// Whether `s`, which [`xml_content`] accepts, is already its own exclusive canonical
/// form (Exclusive XML Canonicalization 1.0, with comments and an empty
/// InclusiveNamespaces PrefixList), which RDF Concepts 2004 §5.1 makes the lexical form of
/// an XML value. It reads `s` without building the form, so [`xml_literal_value`]
/// borrows the spelling when it is canonical.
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
    canonical(s, &mut Uncontrolled).is_ok()
}

fn canonical<W: Work>(s: &str, work: &mut W) -> ParseResult<(), W> {
    if work.find(s, "\r")?.is_some() {
        return Err(Invalid);
    }
    let mut open: Vec<(&str, usize)> = Vec::new();
    let mut scope = CanonicalScope::new::<W>();
    let mut rest = s;
    while let Some(i) = work.find_any(rest, &['<', '&', '>'])? {
        work.step(1)?;
        rest = &rest[i..];
        if rest.starts_with('>') {
            return Err(Invalid);
        }
        if let Some(r) = rest.strip_prefix('&') {
            let end = work.find(r, ";")?.ok_or(Invalid)?;
            if !matches!(&r[..end], "amp" | "lt" | "gt" | "#xD") {
                return Err(Invalid);
            }
            rest = &r[end + 1..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            let end = work.find(r, "-->")?.ok_or(Invalid)?;
            rest = &r[end + 3..];
        } else if rest.starts_with("<![CDATA[") {
            return Err(Invalid);
        } else if let Some(r) = rest.strip_prefix("<?") {
            let end = work.find(r, "?>")?.ok_or(Invalid)?;
            let body = &r[..end];
            let target = work
                .find_any(body, &[' ', '\t', '\n'])?
                .unwrap_or(body.len());
            let data = &body[target..];
            if !data.is_empty() {
                let text = data.strip_prefix(' ').ok_or(Invalid)?;
                if text.is_empty() || text.starts_with([' ', '\t', '\n']) {
                    return Err(Invalid);
                }
            }
            rest = &r[end + 2..];
        } else if let Some(r) = rest.strip_prefix("</") {
            let end = work.find(r, ">")?.ok_or(Invalid)?;
            let (opened, checkpoint) = open.pop().ok_or(Invalid)?;
            if work.compare(&r[..end], opened)? != Ordering::Equal {
                return Err(Invalid);
            }
            scope.restore(checkpoint, work)?;
            rest = &r[end + 1..];
        } else {
            let (name, checkpoint, after) = canonical_start_tag(&rest[1..], &mut scope, work)?;
            open.push((name, checkpoint));
            rest = after;
        }
    }
    open.is_empty().then_some(()).ok_or(Invalid)
}

struct CanonicalBinding<'a> {
    value: Cow<'a, str>,
    // This binding is visibly used on the current tag when its position is in the
    // tag's undo entries and its corresponding use bit is set.
    declaration: usize,
}

/// The namespace bindings in effect in canonical content, by prefix with `""` for the
/// default namespace. Every accepted declaration is on an element that uses it.
struct CanonicalScope<'a> {
    bindings: KeyMap<&'a str, CanonicalBinding<'a>>,
    undo: Vec<(&'a str, Option<CanonicalBinding<'a>>)>,
}

impl<'a> CanonicalScope<'a> {
    fn new<W: Work>() -> Self {
        Self {
            bindings: KeyMap::new::<W>(),
            undo: Vec::new(),
        }
    }

    fn restore<W: Work>(&mut self, checkpoint: usize, work: &mut W) -> ParseResult<(), W> {
        while self.undo.len() > checkpoint {
            work.step(1)?;
            let (prefix, previous) = self.undo.pop().expect("canonical undo entry");
            match previous {
                Some(binding) => {
                    self.bindings.insert(prefix, binding, work)?;
                }
                None => {
                    self.bindings.remove(prefix, work)?;
                }
            }
        }
        Ok(())
    }
}

/// An attribute value written as canonical XML writes it.
fn canonical_attribute_value<W: Work>(v: &str, work: &mut W) -> ParseResult<(), W> {
    if work.find_any(v, &['\t', '\n', '<', '"'])?.is_some() {
        return Err(Invalid);
    }
    let mut rest = v;
    while let Some(i) = work.find(rest, "&")? {
        let r = &rest[i + 1..];
        let end = work.find(r, ";")?.ok_or(Invalid)?;
        if !matches!(&r[..end], "amp" | "lt" | "quot" | "#x9" | "#xA" | "#xD") {
            return Err(Invalid);
        }
        rest = &r[end + 1..];
    }
    Ok(())
}

fn declaration(attribute: &str) -> Option<&str> {
    if attribute == "xmlns" {
        Some("")
    } else {
        attribute.strip_prefix("xmlns:")
    }
}

fn mark_use(binding: &CanonicalBinding<'_>, checkpoint: usize, used: &mut [bool]) {
    if let Some(i) = binding.declaration.checked_sub(checkpoint) {
        used[i] = true;
    }
}

/// A canonical start tag after its `<`, entered into `scope`.
fn canonical_start_tag<'a, W: Work>(
    r: &'a str,
    scope: &mut CanonicalScope<'a>,
    work: &mut W,
) -> ParseResult<(&'a str, usize, &'a str), W> {
    let end_name = name_end(r, work)?;
    let name = &r[..end_name];
    let mut rest = &r[end_name..];
    let mut plain: Vec<&str> = Vec::new();
    let checkpoint = scope.undo.len();
    let mut used = Vec::new();
    let mut last_prefix: Option<&str> = None;
    let after = loop {
        work.step(1)?;
        if let Some(after) = rest.strip_prefix('>') {
            break after;
        }
        // A single space, and no empty-element syntax or padding around `=`.
        rest = rest.strip_prefix(' ').ok_or(Invalid)?;
        let end = name_end(rest, work)?;
        if end == 0 {
            return Err(Invalid);
        }
        let attribute = &rest[..end];
        let body = rest[end..].strip_prefix("=\"").ok_or(Invalid)?;
        let close = work.find(body, "\"")?.ok_or(Invalid)?;
        let value = &body[..close];
        canonical_attribute_value(value, work)?;
        rest = &body[close + 1..];
        let Some(prefix) = declaration(attribute) else {
            plain.push(attribute);
            continue;
        };
        if !plain.is_empty() || prefix == "xml" {
            return Err(Invalid);
        }
        if let Some(last) = last_prefix
            && work.compare(last, prefix)? != Ordering::Less
        {
            return Err(Invalid);
        }
        last_prefix = Some(prefix);
        let value = namespace_value(value, work)?;
        let in_effect = scope
            .bindings
            .get(prefix, work)?
            .map(|binding| binding.value.as_ref())
            .or(prefix.is_empty().then_some(""));
        if let Some(previous) = in_effect
            && work.compare(previous, &value)? == Ordering::Equal
        {
            return Err(Invalid);
        }
        let binding = CanonicalBinding {
            value,
            declaration: scope.undo.len(),
        };
        let previous = scope.bindings.insert(prefix, binding, work)?;
        scope.undo.push((prefix, previous));
        used.push(false);
    };
    let (element_prefix, _) = qname(name, work)?;
    if !used.is_empty()
        && let Some(binding) = scope.bindings.get(element_prefix.unwrap_or(""), work)?
    {
        mark_use(binding, checkpoint, &mut used);
    }
    let mut last: Option<(&str, &str)> = None;
    for a in plain {
        work.step(1)?;
        let (prefix, local) = qname(a, work)?;
        let uri = match prefix {
            Some("xml") => XML_NAMESPACE,
            Some(p) => {
                let binding = scope.bindings.get(p, work)?.ok_or(Invalid)?;
                mark_use(binding, checkpoint, &mut used);
                binding.value.as_ref()
            }
            None => "",
        };
        if let Some((last_uri, last_local)) = last {
            let order = match work.compare(last_uri, uri)? {
                Ordering::Equal => work.compare(last_local, local)?,
                order => order,
            };
            if order != Ordering::Less {
                return Err(Invalid);
            }
        }
        last = Some((uri, local));
    }
    for used in used {
        work.step(1)?;
        if !used {
            return Err(Invalid);
        }
    }
    Ok((name, checkpoint, after))
}

/// Whether `s` is namespace-well-formed, self-contained XML content. Every such
/// spelling has an exclusive canonical form, which [`xml_literal_value`] computes, and
/// the lexical space of `rdf:XMLLiteral` holds the spellings that are their own
/// canonical form ([`lexical`]).
pub fn xml_content(s: &str) -> bool {
    content(s, false, &mut Uncontrolled).is_ok()
}

fn xml_value_content(s: &str) -> bool {
    content(s, true, &mut Uncontrolled).is_ok()
}

fn content<W: Work>(s: &str, absolute: bool, work: &mut W) -> ParseResult<(), W> {
    let mut open: Vec<(&str, usize)> = Vec::new();
    let mut namespaces = XmlNamespaces::new::<W>(absolute);
    let mut rest = s;
    while let Some(i) = work.find_any(rest, &['<', '&'])? {
        work.step(1)?;
        check_text(&rest[..i], work)?;
        rest = &rest[i..];
        if let Some(r) = rest.strip_prefix('&') {
            let end = work.find(r, ";")?.ok_or(Invalid)?;
            reference_char(&r[..end], work)?;
            rest = &r[end + 1..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            let end = work.find(r, "-->")?.ok_or(Invalid)?;
            if work.find(&r[..end], "--")?.is_some() || r[..end].ends_with('-') {
                return Err(Invalid);
            }
            check_chars(&r[..end], work)?;
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let end = work.find(r, "]]>")?.ok_or(Invalid)?;
            check_chars(&r[..end], work)?;
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<?") {
            let end = work.find(r, "?>")?.ok_or(Invalid)?;
            let body = &r[..end];
            let target = &body[..work.find_any(body, XML_SPACE)?.unwrap_or(body.len())];
            check_ncname(target, work)?;
            if target.eq_ignore_ascii_case("xml") {
                return Err(Invalid);
            }
            check_chars(body, work)?;
            rest = &r[end + 2..];
        } else if let Some(r) = rest.strip_prefix("</") {
            let end = work.find(r, ">")?.ok_or(Invalid)?;
            let n = trim_end_space(&r[..end], work)?;
            let (opened, checkpoint) = open.pop().ok_or(Invalid)?;
            if work.compare(opened, n)? != Ordering::Equal {
                return Err(Invalid);
            }
            namespaces.restore(checkpoint, work)?;
            rest = &r[end + 1..];
        } else {
            let tag = parse_start_tag(&rest[1..], work)?;
            let checkpoint = namespaces.enter(&tag, work)?;
            if tag.empty {
                namespaces.restore(checkpoint, work)?;
            } else {
                open.push((tag.name, checkpoint));
            }
            rest = tag.after;
        }
    }
    if !open.is_empty() {
        return Err(Invalid);
    }
    check_text(rest, work)
}

fn check_chars<W: Work>(s: &str, work: &mut W) -> ParseResult<(), W> {
    if work
        .scan(s, |chunk| chunk.find(|c| !is_xml_char(c)))?
        .is_some()
    {
        return Err(Invalid);
    }
    Ok(())
}

/// Character data consists of XML characters and excludes `]]>`.
fn check_text<W: Work>(s: &str, work: &mut W) -> ParseResult<(), W> {
    check_chars(s, work)?;
    if work.find(s, "]]>")?.is_some() {
        return Err(Invalid);
    }
    Ok(())
}

fn reference_character(body: &str) -> Option<char> {
    reference_char(body, &mut Uncontrolled).ok()
}

/// A character reference or one of the five predefined entities. Accumulate digits
/// incrementally so a reference with arbitrarily many leading zeroes can be stopped.
fn reference_char<W: Work>(body: &str, work: &mut W) -> ParseResult<char, W> {
    let (digits, radix) = if let Some(hex) = body.strip_prefix("#x") {
        (hex, 16)
    } else if let Some(decimal) = body.strip_prefix('#') {
        (decimal, 10)
    } else {
        return match body {
            "amp" => Ok('&'),
            "lt" => Ok('<'),
            "gt" => Ok('>'),
            "quot" => Ok('"'),
            "apos" => Ok('\''),
            _ => Err(Invalid),
        };
    };
    if digits.is_empty() {
        return Err(Invalid);
    }
    let mut value = 0_u32;
    for byte in digits.bytes() {
        work.step(1)?;
        let digit = char::from(byte).to_digit(radix).ok_or(Invalid)?;
        value = value
            .checked_mul(radix)
            .and_then(|v| v.checked_add(digit))
            .ok_or(Invalid)?;
    }
    char::from_u32(value)
        .filter(|&c| is_xml_char(c))
        .ok_or(Invalid)
}

const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

fn name_end<W: Work>(s: &str, work: &mut W) -> ParseResult<usize, W> {
    Ok(work
        .scan(s, |chunk| chunk.find(|c| !is_name_char(c)))?
        .unwrap_or(s.len()))
}

fn check_ncname<W: Work>(s: &str, work: &mut W) -> ParseResult<(), W> {
    let first = s
        .chars()
        .next()
        .filter(|&c| c != ':' && is_name_start(c))
        .ok_or(Invalid)?;
    if work
        .scan(&s[first.len_utf8()..], |chunk| {
            chunk.find(|c| c == ':' || !is_name_char(c))
        })?
        .is_some()
    {
        return Err(Invalid);
    }
    Ok(())
}

fn trim_space<'a, W: Work>(s: &'a str, work: &mut W) -> ParseResult<&'a str, W> {
    let start = work
        .scan(s, |chunk| chunk.find(|c| !XML_SPACE.contains(&c)))?
        .unwrap_or(s.len());
    Ok(&s[start..])
}

fn trim_end_space<'a, W: Work>(mut s: &'a str, work: &mut W) -> ParseResult<&'a str, W> {
    if !W::CONTROLLED {
        return Ok(s.trim_end_matches(XML_SPACE));
    }
    while s
        .as_bytes()
        .last()
        .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
    {
        work.step(1)?;
        s = &s[..s.len() - 1];
    }
    Ok(s)
}

fn xml_qname(s: &str) -> Option<(Option<&str>, &str)> {
    qname(s, &mut Uncontrolled).ok()
}

/// A QName has one optional colon, with an NCName on both sides.
fn qname<'a, W: Work>(s: &'a str, work: &mut W) -> ParseResult<(Option<&'a str>, &'a str), W> {
    if let Some(colon) = work.find(s, ":")? {
        let (prefix, local) = (&s[..colon], &s[colon + 1..]);
        check_ncname(prefix, work)?;
        check_ncname(local, work)?;
        Ok((Some(prefix), local))
    } else {
        check_ncname(s, work)?;
        Ok((None, s))
    }
}

/// XML 1.0 line-ending and CDATA attribute-value normalization, without collapsing
/// spaces or applying literal-whitespace normalization to referenced characters.
#[doc(hidden)]
pub fn xml_namespace_value(s: &str) -> Option<Cow<'_, str>> {
    namespace_value(s, &mut Uncontrolled).ok()
}

fn namespace_value<'a, W: Work>(s: &'a str, work: &mut W) -> ParseResult<Cow<'a, str>, W> {
    if work.find_any(s, &['&', '\t', '\r', '\n'])?.is_none() {
        return Ok(Cow::Borrowed(s));
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        work.step(c.len_utf8())?;
        rest = &rest[c.len_utf8()..];
        match c {
            '&' => {
                let end = work.find(rest, ";")?.ok_or(Invalid)?;
                out.push(reference_char(&rest[..end], work)?);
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
    Ok(Cow::Owned(out))
}

struct XmlNamespace<'a> {
    id: usize,
    value: Rc<Cow<'a, str>>,
}

/// Only declarations introduced by active elements are retained. A checkpoint is
/// an undo-stack position, not a copy of the inherited namespace map. URI aliases
/// share a local identity so attributes do not repeatedly compare long URI text.
struct XmlNamespaces<'a> {
    bindings: KeyMap<&'a str, XmlNamespace<'a>>,
    values: KeyMap<Rc<Cow<'a, str>>, usize>,
    undo: Vec<(&'a str, Option<XmlNamespace<'a>>)>,
    next_id: usize,
    absolute: bool,
}

impl<'a> XmlNamespaces<'a> {
    fn new<W: Work>(absolute: bool) -> Self {
        Self {
            bindings: KeyMap::new::<W>(),
            values: KeyMap::new::<W>(),
            undo: Vec::new(),
            next_id: 0,
            absolute,
        }
    }

    fn declare<W: Work>(
        &mut self,
        prefix: &'a str,
        value: Cow<'a, str>,
        work: &mut W,
    ) -> ParseResult<(), W> {
        namespace_uri(&value, self.absolute, work)?;
        if prefix == "xmlns" || value == XMLNS_NAMESPACE {
            return Err(Invalid);
        }
        if prefix == "xml" {
            return (value == XML_NAMESPACE).then_some(()).ok_or(Invalid);
        }
        if value == XML_NAMESPACE || (!prefix.is_empty() && value.is_empty()) {
            return Err(Invalid);
        }
        let namespace = if let Some((value, &id)) = self.values.get_key_value(&value, work)? {
            XmlNamespace {
                id,
                value: Rc::clone(value),
            }
        } else {
            // Each new id consumes a declaration in the input.
            self.next_id += 1;
            let value = Rc::new(value);
            self.values.insert(Rc::clone(&value), self.next_id, work)?;
            XmlNamespace {
                id: self.next_id,
                value,
            }
        };
        let previous = self.bindings.insert(prefix, namespace, work)?;
        self.undo.push((prefix, previous));
        Ok(())
    }

    fn uri_id<W: Work>(&self, prefix: &str, work: &mut W) -> ParseResult<usize, W> {
        if prefix == "xml" {
            Ok(0)
        } else {
            self.bindings
                .get(prefix, work)?
                .map(|namespace| namespace.id)
                .ok_or(Invalid)
        }
    }

    fn enter<W: Work>(&mut self, tag: &XmlStartTag<'a>, work: &mut W) -> ParseResult<usize, W> {
        let checkpoint = self.undo.len();
        for &(attribute, value) in &tag.attributes {
            work.step(1)?;
            match qname(attribute, work)? {
                (None, "xmlns") => self.declare("", namespace_value(value, work)?, work)?,
                (Some("xmlns"), prefix) => {
                    self.declare(prefix, namespace_value(value, work)?, work)?;
                }
                _ => {}
            }
        }
        if let (Some(prefix), _) = qname(tag.name, work)? {
            if prefix == "xmlns" {
                return Err(Invalid);
            }
            self.uri_id(prefix, work)?;
        }
        let mut expanded = KeyMap::new::<W>();
        for &(attribute, _) in &tag.attributes {
            work.step(1)?;
            let (prefix, local) = qname(attribute, work)?;
            if attribute == "xmlns" || prefix == Some("xmlns") {
                continue;
            }
            // The default namespace never applies to unprefixed attributes.
            let uri = match prefix {
                Some(prefix) => Some(self.uri_id(prefix, work)?),
                None => None,
            };
            if expanded.insert((uri, local), (), work)?.is_some() {
                return Err(Invalid);
            }
        }
        Ok(checkpoint)
    }

    fn restore<W: Work>(&mut self, checkpoint: usize, work: &mut W) -> ParseResult<(), W> {
        while self.undo.len() > checkpoint {
            work.step(1)?;
            let (prefix, previous) = self.undo.pop().expect("namespace undo entry");
            let current = self
                .bindings
                .remove(prefix, work)?
                .expect("active namespace binding");
            if let Some(previous) = previous {
                self.bindings.insert(prefix, previous, work)?;
            }
            // The table and this removed binding are the final two owners when
            // no active or shadowed declaration still needs the URI.
            if Rc::strong_count(&current.value) == 2 {
                self.values.remove(current.value.as_ref(), work)?;
            }
        }
        Ok(())
    }
}

struct XmlStartTag<'a> {
    name: &'a str,
    attributes: Vec<(&'a str, &'a str)>,
    after: &'a str,
    empty: bool,
}

fn start_tag(r: &str) -> Option<XmlStartTag<'_>> {
    parse_start_tag(r, &mut Uncontrolled).ok()
}

/// A start tag after its `<`, with its name, attributes, following text and empty flag.
fn parse_start_tag<'a, W: Work>(r: &'a str, work: &mut W) -> ParseResult<XmlStartTag<'a>, W> {
    let end_name = name_end(r, work)?;
    let n = &r[..end_name];
    qname(n, work)?;
    let mut rest = &r[end_name..];
    let mut seen = KeyMap::new::<W>();
    let mut attributes = Vec::new();
    loop {
        work.step(1)?;
        let trimmed = trim_space(rest, work)?;
        let spaced = trimmed.len() < rest.len();
        rest = trimmed;
        let empty = rest.starts_with("/>");
        if let Some(after) = rest.strip_prefix(if empty { "/>" } else { ">" }) {
            return Ok(XmlStartTag {
                name: n,
                attributes,
                after,
                empty,
            });
        }
        if !spaced {
            return Err(Invalid);
        }
        let end_attr = name_end(rest, work)?;
        let attr = &rest[..end_attr];
        qname(attr, work)?;
        if seen.insert(attr, (), work)?.is_some() {
            return Err(Invalid);
        }
        rest = trim_space(&rest[end_attr..], work)?;
        rest = trim_space(rest.strip_prefix('=').ok_or(Invalid)?, work)?;
        let quote = match rest.as_bytes().first() {
            Some(b'"') => "\"",
            Some(b'\'') => "'",
            _ => return Err(Invalid),
        };
        let body = &rest[1..];
        let close = work.find(body, quote)?.ok_or(Invalid)?;
        let value = &body[..close];
        if work.find(value, "<")?.is_some() {
            return Err(Invalid);
        }
        check_chars(value, work)?;
        let mut v = value;
        while let Some(i) = work.find(v, "&")? {
            let r = &v[i + 1..];
            let end = work.find(r, ";")?.ok_or(Invalid)?;
            reference_char(&r[..end], work)?;
            v = &r[end + 1..];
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

/// An upper bound on the heap bytes that [`xml_literal_value`] holds at once, with the
/// namespace check, found without allocating: the form up to its cap, the decoded values
/// of the declarations and attributes, the scope's entries and one tag's sorted
/// attributes.
pub fn xml_value_scratch(s: &str) -> usize {
    let counts = delimiters(s, &mut Uncontrolled).unwrap_or_else(|_| unreachable!());
    let Delimiters { tags, attributes } = counts;
    let entries = attributes.saturating_add(1);
    content_scratch(s.len(), &counts, false)
        .saturating_add(xml_canonical_cap(s).saturating_mul(2))
        .saturating_add(vec_scratch::<(&str, usize, usize)>(tags))
        .saturating_add(btree_map_bytes::<&str, Cow<'_, str>>(entries).saturating_mul(2))
        .saturating_add(vec_scratch::<(&str, Option<Cow<'_, str>>)>(attributes).saturating_mul(2))
        .saturating_add(vec_scratch::<(&str, &str, Cow<'_, str>)>(attributes))
        // An allowance for the recognizer's visible-use tracking and the writer's
        // used prefixes of one tag.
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
fn push_text_char(out: &mut Capped, c: char) -> Option<()> {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '\r' => out.push_str("&#xD;"),
        c => out.push(c),
    }
}

/// Writes `v`, a decoded attribute value, as a canonical attribute value does.
fn push_attribute_value(out: &mut Capped, v: &str) -> Option<()> {
    for c in v.chars() {
        match c {
            '&' => out.push_str("&amp;")?,
            '<' => out.push_str("&lt;")?,
            '"' => out.push_str("&quot;")?,
            '\t' => out.push_str("&#x9;")?,
            '\n' => out.push_str("&#xA;")?,
            '\r' => out.push_str("&#xD;")?,
            c => out.push(c)?,
        }
    }
    Some(())
}

/// Writes `raw` with its line breaks normalized to line feeds, for the content of
/// comments and processing instructions, which canonical XML writes as they are.
fn push_normalized(out: &mut Capped, raw: &str) -> Option<()> {
    let mut rest = raw;
    while let Some(i) = rest.find('\r') {
        out.push_str(&rest[..i])?;
        out.push('\n')?;
        rest = &rest[i + 1..];
        rest = rest.strip_prefix('\n').unwrap_or(rest);
    }
    out.push_str(rest)
}

/// Writes character data `raw`, with references decoded and line breaks normalized,
/// escaped as canonical text. `references` is false inside a CDATA section.
fn push_character_data(out: &mut Capped, raw: &str, references: bool) -> Option<()> {
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '\r' => {
                rest = rest.strip_prefix('\n').unwrap_or(rest);
                out.push('\n')?;
            }
            '&' if references => {
                let end = rest.find(';')?;
                push_text_char(out, reference_character(&rest[..end])?)?;
                rest = &rest[end + 1..];
            }
            c => push_text_char(out, c)?,
        }
    }
    Some(())
}

/// A canonical form being written. It refuses an append that would take it past its cap
/// before allocating for it, and grows its buffer at most to the cap, so a form that
/// fails holds no more than `cap` bytes at any point.
struct Capped {
    out: String,
    cap: usize,
}

impl Capped {
    fn new(cap: usize, hint: usize) -> Self {
        Capped {
            out: String::with_capacity(hint.min(cap)),
            cap,
        }
    }

    fn push_str(&mut self, s: &str) -> Option<()> {
        let need = self.out.len().checked_add(s.len())?;
        if need > self.cap {
            return None;
        }
        if need > self.out.capacity() {
            let grown = self
                .out
                .capacity()
                .saturating_mul(2)
                .max(need)
                .min(self.cap);
            self.out.reserve_exact(grown - self.out.len());
        }
        self.out.push_str(s);
        Some(())
    }

    fn push(&mut self, c: char) -> Option<()> {
        self.push_str(c.encode_utf8(&mut [0; 4]))
    }
}

/// The exclusive canonical form of `s`, which [`xml_content`] accepts, or `None` when
/// the form passes `cap` bytes.
fn xml_canonicalize(s: &str, cap: usize) -> Option<String> {
    let mut out = Capped::new(cap, s.len());
    xml_canonicalize_into(s, &mut out)?;
    Some(out.out)
}

/// Writes the exclusive canonical form of `s` into `out`, failing when it passes the cap.
fn xml_canonicalize_into(s: &str, out: &mut Capped) -> Option<()> {
    let mut scope = Bindings::default();
    let mut rendered = Bindings::default();
    let mut open: Vec<(&str, usize, usize)> = Vec::new();
    let mut rest = s;
    loop {
        let i = rest.find('<').unwrap_or(rest.len());
        push_character_data(out, &rest[..i], true)?;
        rest = &rest[i..];
        if rest.is_empty() {
            break;
        }
        if let Some(r) = rest.strip_prefix("<!--") {
            let end = r.find("-->")?;
            out.push_str("<!--")?;
            push_normalized(out, &r[..end])?;
            out.push_str("-->")?;
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let end = r.find("]]>")?;
            push_character_data(out, &r[..end], false)?;
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<?") {
            let end = r.find("?>")?;
            let body = &r[..end];
            let t = body.find([' ', '\t', '\r', '\n']).unwrap_or(body.len());
            let data = body[t..].trim_start_matches([' ', '\t', '\r', '\n']);
            out.push_str("<?")?;
            out.push_str(&body[..t])?;
            if !data.is_empty() {
                out.push(' ')?;
                push_normalized(out, data)?;
            }
            out.push_str("?>")?;
            rest = &r[end + 2..];
        } else if let Some(r) = rest.strip_prefix("</") {
            let end = r.find('>')?;
            let (name, in_scope, was_rendered) = open.pop()?;
            out.push_str("</")?;
            out.push_str(name)?;
            out.push('>')?;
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
            out.push('<')?;
            out.push_str(tag.name)?;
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
                out.push_str(if p.is_empty() { " xmlns" } else { " xmlns:" })?;
                out.push_str(p)?;
                out.push_str("=\"")?;
                push_attribute_value(out, &value)?;
                out.push('"')?;
                rendered.set(p, value);
            }
            fn local(a: &str) -> &str {
                a.split_once(':').map_or(a, |(_, l)| l)
            }
            plain.sort_by(|a, b| (a.1, local(a.0)).cmp(&(b.1, local(b.0))));
            for (attribute, _, value) in &plain {
                out.push(' ')?;
                out.push_str(attribute)?;
                out.push_str("=\"")?;
                push_attribute_value(out, value)?;
                out.push('"')?;
            }
            out.push('>')?;
            if tag.empty {
                out.push_str("</")?;
                out.push_str(tag.name)?;
                out.push('>')?;
                scope.restore(checkpoints.0);
                rendered.restore(checkpoints.1);
            } else {
                open.push((tag.name, checkpoints.0, checkpoints.1));
            }
            rest = tag.after;
        }
    }
    Some(())
}

#[cfg(test)]
mod control_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lexical_space_holds_only_canonical_content() {
        for s in [
            "",
            "text",
            "<a></a>",
            "<a x=\"1\" y=\"2\"></a>",
            "<p:a xmlns:p=\"urn:p\"></p:a>",
            "a &amp; b &lt; c &gt; d",
            "<a><!--keep--><?pi data?>&#xD;</a>",
        ] {
            assert!(lexical(s), "{s:?}");
            assert_eq!(xml_literal_value(s).as_deref(), Some(s));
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
            let form = xml_literal_value(s).expect("a canonical form");
            assert!(lexical(&form), "{form:?}");
        }
        // content that is not namespace-well-formed is outside the space
        for s in ["<a>", "<p:a></p:a>", "<a x='1' x='2'></a>"] {
            assert!(!lexical(s), "{s:?}");
            assert_eq!(xml_literal_value(s), None, "{s:?}");
        }
    }

    // Canonical XML 1.0 §2.1 fails on a relative namespace URI, so content that declares
    // one has no canonical form, and the canonical-looking spelling is not lexical either
    #[test]
    fn relative_namespaces_are_outside_the_lexical_space() {
        for s in [
            "<p:a xmlns:p=\"relative\"></p:a>",
            "<a xmlns=\"rel\"></a>",
            "<a xmlns=\"#frag\"></a>",
            "<p:a xmlns:p=\"../up\" p:x=\"1\"></p:a>",
        ] {
            assert!(xml_content(s), "{s:?}");
            assert!(xml_canonical(s), "{s:?}");
            assert!(!lexical(s), "{s:?}");
            assert_eq!(xml_literal_value(s), None, "{s:?}");
        }
        assert_eq!(xml_literal_value("<a  xmlns='rel' y='2' x='1'/>"), None);
        // an absolute one is kept
        assert!(lexical("<p:a xmlns:p=\"urn:p\"></p:a>"));
        assert!(lexical("<a xmlns=\"http://example.org/ns\"></a>"));
    }

    #[test]
    fn a_form_past_its_cap_has_no_value() {
        let mut s = String::from("<a xmlns:p='urn:a-rather-long-namespace-name-to-repeat'>");
        for _ in 0..2000 {
            s.push_str("<p:b/>");
        }
        s.push_str("</a>");
        assert!(xml_content(&s));
        assert_eq!(xml_literal_value(&s), None);
        assert!(!lexical(&s));
        assert!(xml_value_scratch(&s) >= xml_canonical_cap(&s));
    }

    // the builder refuses an append past its cap before it allocates for it, so its
    // buffer never grows beyond the cap, whether the form fits or not
    #[test]
    fn the_builder_never_allocates_past_its_cap() {
        // 8,204 bytes of CDATA whose 8,192 ampersands each take five bytes as text
        let s = format!("<![CDATA[{}]]>", "&".repeat(8192));
        assert_eq!(s.len(), 8204);
        let cap = xml_canonical_cap(&s);
        assert_eq!(cap, 33_840);
        let mut out = Capped::new(cap, s.len());
        assert_eq!(xml_canonicalize_into(&s, &mut out), None);
        assert!(out.out.len() <= cap, "{}", out.out.len());
        assert!(out.out.capacity() <= cap, "{} > {cap}", out.out.capacity());
        assert_eq!(xml_canonicalize(&s, cap), None);
        // a form that fits grows to its length, and never past the cap: 6,000 `<` take
        // four bytes each against a cap of 25,072
        let s = format!("<![CDATA[{}]]>", "<".repeat(6000));
        let cap = xml_canonical_cap(&s);
        assert_eq!(cap, 25_072);
        let mut out = Capped::new(cap, s.len());
        assert_eq!(xml_canonicalize_into(&s, &mut out), Some(()));
        assert_eq!(out.out.len(), 24_000);
        assert!(out.out.capacity() <= cap, "{} > {cap}", out.out.capacity());
        // an append that ends exactly at the cap is taken
        let mut out = Capped::new(5, 0);
        assert_eq!(out.push_str("&amp;"), Some(()));
        assert_eq!(out.push('x'), None);
        assert!(out.out.capacity() <= 5);
    }
}
