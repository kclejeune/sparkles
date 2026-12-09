//! Sparkles patch: the exclusive canonical form of `rdf:parseType="Literal"` content,
//! written from the events the reader reads.
//!
//! RDF/XML Syntax 2004 §7.2.17 makes the literal of such content the result of Exclusive
//! XML Canonicalization 1.0 with comments and an empty InclusiveNamespaces PrefixList,
//! and RDF Concepts 2004 §5.1 admits only that spelling in the lexical space of
//! `rdf:XMLLiteral`. The form follows Canonical XML 1.0 §§1.1, 2.2 and 2.3 and exclusive
//! canonicalization §3. Line breaks are normalized, so a literal carriage return becomes a
//! line feed while a character reference to one stays `&#xD;`. Text escapes `&`, `<`, `>`
//! and carriage return, CDATA sections become text, and comments and processing
//! instructions are kept. A start tag writes its namespace declarations, the default
//! first and then by prefix, and then its attributes by namespace URI and local name. A
//! declaration appears only on an element that visibly uses its prefix and only when the
//! nearest ancestor that uses the prefix does not bind it to the same value, and `xml`
//! is never declared. An empty element becomes a start and end tag pair.
//!
//! Canonicalization fails on a namespace URI that is relative, which Canonical XML 1.0
//! §2.1 makes an error, and the form is not written for content that is not
//! namespace-well-formed or whose form passes [`GROWTH`] times its source plus [`SLACK`]
//! bytes. In those cases the parser keeps the spelling that the upstream writer gives.
//! The canonicalizer was written from the recommendations, and no canonicalization
//! library source was read or copied.

use oxiri::Iri;
use quick_xml::NsReader;
use quick_xml::escape::resolve_xml_entity;
use quick_xml::events::BytesStart;
use quick_xml::name::{QName, ResolveResult};
use std::collections::HashMap;

/// How many times the bytes of its source, or of the upstream spelling when that is
/// longer, the canonical form of a literal may take beyond [`SLACK`].
pub const GROWTH: usize = 4;
/// The bytes every canonical form may take beyond [`GROWTH`] times its source.
pub const SLACK: usize = 1024;

const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";

/// The canonical form is not defined for the content, or passes its cap.
#[derive(Debug)]
pub struct Failed;

/// The canonical form of one literal as it is read.
pub struct CanonicalLiteral {
    out: String,
    /// the source position where the literal's content starts
    start: u64,
    /// the bindings the nearest ancestors that use each prefix have, by prefix with `""`
    /// for the default namespace
    rendered: HashMap<String, String>,
    undo: Vec<(String, Option<String>)>,
    open: Vec<(String, usize)>,
    scratch: String,
}

struct Attribute {
    qname: String,
    uri: String,
    local: usize,
    value: String,
}

impl Attribute {
    fn local(&self) -> &str {
        &self.qname[self.local..]
    }
}

impl CanonicalLiteral {
    pub fn new(start: u64) -> Self {
        Self {
            out: String::new(),
            start,
            rendered: HashMap::new(),
            undo: Vec::new(),
            open: Vec::new(),
            scratch: String::new(),
        }
    }

    /// The most bytes the form may take when the reader is at `position` and the
    /// upstream spelling takes `upstream` bytes.
    pub fn cap(&self, position: u64, upstream: usize) -> usize {
        let source = usize::try_from(position.saturating_sub(self.start)).unwrap_or(usize::MAX);
        source
            .max(upstream)
            .saturating_mul(GROWTH)
            .saturating_add(SLACK)
    }

    pub fn into_string(self) -> String {
        self.out
    }

    /// Appends the scratch to the form, refusing it before any allocation past `cap`
    /// and growing the form's buffer at most to `cap`.
    fn commit(&mut self, cap: usize) -> Result<(), Failed> {
        let need = self
            .out
            .len()
            .checked_add(self.scratch.len())
            .ok_or(Failed)?;
        if need > cap {
            return Err(Failed);
        }
        if need > self.out.capacity() {
            let grown = self.out.capacity().saturating_mul(2).max(need).min(cap);
            self.out.reserve_exact(grown - self.out.len());
        }
        self.out.push_str(&self.scratch);
        self.scratch.clear();
        Ok(())
    }

    /// Writes the start tag `event`, whose namespaces `reader` has entered.
    pub fn start<R>(
        &mut self,
        reader: &NsReader<R>,
        event: &BytesStart<'_>,
        entities: &HashMap<String, String>,
        cap: usize,
    ) -> Result<(), Failed> {
        let decoder = reader.decoder();
        let qname = event.name();
        let name = decoder
            .decode(qname.as_ref())
            .map_err(|_| Failed)?
            .into_owned();
        let mut used: Vec<(String, String)> = Vec::new();
        match event.name().prefix() {
            Some(p) if p.as_ref() == b"xml" => {}
            Some(p) if p.as_ref() == b"xmlns" => return Err(Failed),
            prefix => {
                let prefix = match prefix {
                    Some(p) => decoder.decode(p.as_ref()).map_err(|_| Failed)?.into_owned(),
                    None => String::new(),
                };
                let (resolved, _) = reader.resolve_element(event.name());
                used.push((prefix, namespace(reader, resolved, entities)?));
            }
        }
        let mut attributes = Vec::new();
        for attribute in event.attributes() {
            let attribute = attribute.map_err(|_| Failed)?;
            let key = attribute.key;
            if key.as_namespace_binding().is_some() {
                let raw = decoder.decode(&attribute.value).map_err(|_| Failed)?;
                let value = attribute_value(&raw, entities)?;
                if !value.is_empty() && (!value.is_ascii() || Iri::parse(value.as_str()).is_err()) {
                    return Err(Failed);
                }
                continue;
            }
            let qname = decoder
                .decode(key.as_ref())
                .map_err(|_| Failed)?
                .into_owned();
            let raw = decoder.decode(&attribute.value).map_err(|_| Failed)?;
            let value = attribute_value(&raw, entities)?;
            let (uri, local) = match key.prefix() {
                None => (String::new(), 0),
                Some(p) => {
                    let local = p.as_ref().len() + 1;
                    if p.as_ref() == b"xml" {
                        (XML_NAMESPACE.to_owned(), local)
                    } else {
                        let (resolved, _) = reader.resolve_attribute(QName(key.as_ref()));
                        let uri = namespace(reader, resolved, entities)?;
                        let prefix = qname[..local - 1].to_owned();
                        used.push((prefix, uri.clone()));
                        (uri, local)
                    }
                }
            };
            attributes.push(Attribute {
                qname,
                uri,
                local,
                value,
            });
        }
        attributes.sort_by(|a, b| (a.uri.as_str(), a.local()).cmp(&(b.uri.as_str(), b.local())));
        if attributes
            .windows(2)
            .any(|w| (w[0].uri.as_str(), w[0].local()) == (w[1].uri.as_str(), w[1].local()))
        {
            // two attributes with one expanded name: not namespace-well-formed
            return Err(Failed);
        }
        used.sort_unstable();
        used.dedup();
        let checkpoint = self.undo.len();
        self.scratch.push('<');
        self.scratch.push_str(&name);
        for (prefix, value) in used {
            if !value.is_empty() && (!value.is_ascii() || Iri::parse(value.as_str()).is_err()) {
                // a namespace name must be an absolute URI (Canonical XML 1.0 §2.1)
                return Err(Failed);
            }
            let in_effect = self.rendered.get(&prefix).map(String::as_str);
            if in_effect == Some(value.as_str()) || (in_effect.is_none() && value.is_empty()) {
                continue;
            }
            if prefix.is_empty() {
                self.scratch.push_str(" xmlns=\"");
            } else {
                self.scratch.push_str(" xmlns:");
                self.scratch.push_str(&prefix);
                self.scratch.push_str("=\"");
            }
            push_attribute_value(&mut self.scratch, &value);
            self.scratch.push('"');
            let previous = self.rendered.insert(prefix.clone(), value);
            self.undo.push((prefix, previous));
        }
        for a in &attributes {
            self.scratch.push(' ');
            self.scratch.push_str(&a.qname);
            self.scratch.push_str("=\"");
            push_attribute_value(&mut self.scratch, &a.value);
            self.scratch.push('"');
        }
        self.scratch.push('>');
        self.open.push((name, checkpoint));
        self.commit(cap)
    }

    /// Writes the end tag of the innermost open element.
    pub fn end(&mut self, cap: usize) -> Result<(), Failed> {
        let (name, checkpoint) = self.open.pop().ok_or(Failed)?;
        while self.undo.len() > checkpoint {
            let (prefix, previous) = self.undo.pop().ok_or(Failed)?;
            match previous {
                Some(v) => self.rendered.insert(prefix, v),
                None => self.rendered.remove(&prefix),
            };
        }
        self.scratch.push_str("</");
        self.scratch.push_str(&name);
        self.scratch.push('>');
        self.commit(cap)
    }

    /// Writes character data, with its references decoded unless it is a CDATA section.
    pub fn text<R>(
        &mut self,
        reader: &NsReader<R>,
        raw: &[u8],
        cdata: bool,
        entities: &HashMap<String, String>,
        cap: usize,
    ) -> Result<(), Failed> {
        let raw = reader.decoder().decode(raw).map_err(|_| Failed)?;
        let mut rest = raw.as_ref();
        while let Some(c) = rest.chars().next() {
            rest = &rest[c.len_utf8()..];
            match c {
                '\r' => {
                    rest = rest.strip_prefix('\n').unwrap_or(rest);
                    self.scratch.push('\n');
                }
                '&' if !cdata => {
                    let end = rest.find(';').ok_or(Failed)?;
                    match reference(&rest[..end], entities)? {
                        Reference::Char(c) => push_text_char(&mut self.scratch, c),
                        Reference::Text(t) => {
                            for c in t.chars() {
                                push_text_char(&mut self.scratch, c);
                            }
                        }
                    }
                    rest = &rest[end + 1..];
                }
                c => push_text_char(&mut self.scratch, c),
            }
        }
        self.commit(cap)
    }

    /// Writes a comment, whose content is the raw text between `<!--` and `-->`.
    pub fn comment<R>(
        &mut self,
        reader: &NsReader<R>,
        raw: &[u8],
        cap: usize,
    ) -> Result<(), Failed> {
        let raw = reader.decoder().decode(raw).map_err(|_| Failed)?;
        self.scratch.push_str("<!--");
        push_normalized(&mut self.scratch, &raw);
        self.scratch.push_str("-->");
        self.commit(cap)
    }

    /// Writes a processing instruction, whose content is the raw text between `<?` and
    /// `?>`: its target, then a space and its data without leading whitespace when the
    /// data is not empty.
    pub fn processing_instruction<R>(
        &mut self,
        reader: &NsReader<R>,
        raw: &[u8],
        cap: usize,
    ) -> Result<(), Failed> {
        let raw = reader.decoder().decode(raw).map_err(|_| Failed)?;
        let space = [' ', '\t', '\r', '\n'];
        let t = raw.find(space).unwrap_or(raw.len());
        let data = raw[t..].trim_start_matches(space);
        self.scratch.push_str("<?");
        self.scratch.push_str(&raw[..t]);
        if !data.is_empty() {
            self.scratch.push(' ');
            push_normalized(&mut self.scratch, data);
        }
        self.scratch.push_str("?>");
        self.commit(cap)
    }
}

/// The decoded, normalized namespace name a prefix resolves to, with `""` for no
/// default namespace.
fn namespace<R>(
    reader: &NsReader<R>,
    resolved: ResolveResult<'_>,
    entities: &HashMap<String, String>,
) -> Result<String, Failed> {
    match resolved {
        ResolveResult::Bound(ns) => {
            let raw = reader.decoder().decode(ns.as_ref()).map_err(|_| Failed)?;
            attribute_value(&raw, entities)
        }
        ResolveResult::Unbound => Ok(String::new()),
        ResolveResult::Unknown(_) => Err(Failed),
    }
}

enum Reference<'a> {
    Char(char),
    Text(&'a str),
}

/// The body of a reference `&…;`: a character reference, a predefined entity or one
/// the document type declares.
fn reference<'a>(
    body: &'a str,
    entities: &'a HashMap<String, String>,
) -> Result<Reference<'a>, Failed> {
    let code = if let Some(h) = body.strip_prefix("#x") {
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Failed);
        }
        Some(u32::from_str_radix(h, 16).map_err(|_| Failed)?)
    } else if let Some(d) = body.strip_prefix('#') {
        if !d.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Failed);
        }
        Some(d.parse::<u32>().map_err(|_| Failed)?)
    } else {
        None
    };
    if let Some(code) = code {
        return char::from_u32(code)
            .filter(|c| is_xml_char(*c))
            .map(Reference::Char)
            .ok_or(Failed);
    }
    resolve_xml_entity(body)
        .or_else(|| entities.get(body).map(String::as_str))
        .map(Reference::Text)
        .ok_or(Failed)
}

fn is_xml_char(c: char) -> bool {
    matches!(c, '\u{9}' | '\u{A}' | '\u{D}' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

/// An attribute value after XML 1.0 line-end and attribute-value normalization: each
/// literal whitespace character becomes a space, and a character reference keeps the
/// character it names.
fn attribute_value(raw: &str, entities: &HashMap<String, String>) -> Result<String, Failed> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '\r' => {
                rest = rest.strip_prefix('\n').unwrap_or(rest);
                out.push(' ');
            }
            '\t' | '\n' => out.push(' '),
            '&' => {
                let end = rest.find(';').ok_or(Failed)?;
                match reference(&rest[..end], entities)? {
                    Reference::Char(c) => out.push(c),
                    Reference::Text(t) => {
                        out.extend(t.chars().map(|c| match c {
                            '\t' | '\n' | '\r' => ' ',
                            c => c,
                        }));
                    }
                }
                rest = &rest[end + 1..];
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

fn push_text_char(out: &mut String, c: char) {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '\r' => out.push_str("&#xD;"),
        c => out.push(c),
    }
}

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

/// Writes `raw` with its line breaks normalized to line feeds.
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
