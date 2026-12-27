//! TriX, RDF triples in XML (Carroll and Stickler, HPL-2004-56), read and written as
//! Apache Jena reads and writes it.
//!
//! A document is a `<trix>` (or `<TriX>`) element holding `<graph>` elements. A graph
//! may start with its name (`<uri>`, `<id>` or `<qname>`); a graph without a name holds
//! triples of the default graph. A `<triple>` holds three terms: `<uri>`, `<id>` (a blank
//! node), `<qname>` (a prefixed name resolved against the XML namespaces in scope),
//! `<plainLiteral>` with an optional `xml:lang`, `<typedLiteral datatype="…">`, or a
//! nested `<triple>`, which is a triple term. The content of an `rdf:XMLLiteral` typed
//! literal is the literal's XML, kept as it was written. Elements are recognised by
//! their local names, whatever their namespace, as Jena does.
//!
//! As in Jena, plain literals are simple literals (`xsd:string`) and language-tagged
//! strings, and every other literal is a typed literal. A directional language string
//! is a `plainLiteral` whose `xml:lang` carries the direction after `--` (`en--ltr`), the
//! form Jena's reader understands.
//!
//! The writer follows Jena's `StreamWriterTriX`: a `<trix>` root in the TriX namespace,
//! one `<graph>` element per run of quads of a graph, the default graph's without a
//! name, full IRIs in `<uri>` and two-space indentation.

use crate::fast_validate::{fast_valid_lang_tag, fast_valid_strict_iri};
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{
    BaseDirection, BlankNode, GraphName, GraphNameRef, Literal, NamedNode, NamedOrBlankNode, Quad,
    QuadRef, Term, TermRef, Triple, TripleRef,
};
use quick_xml::escape::unescape;
use quick_xml::events::{BytesRef, Event};
use quick_xml::name::{QName, ResolveResult};
use quick_xml::reader::NsReader;
use rustc_hash::FxHashMap;
use std::io::{self, BufRead, Write};

/// The TriX namespace, on the root element the writer writes.
pub const NAMESPACE: &str = "http://www.w3.org/2004/03/trix/trix-1/";

/// The media type the writer's output is sent as.
pub const MEDIA_TYPE: &str = "application/trix+xml";

/// The file extension of TriX documents.
pub const FILE_EXTENSION: &str = "trix";

/// Whether `media_type` (parameters allowed) is TriX: `application/trix+xml` or Jena's
/// `application/trix`.
pub fn is_media_type(media_type: &str) -> bool {
    let base = media_type.split(';').next().unwrap_or("").trim();
    base.eq_ignore_ascii_case("application/trix+xml")
        || base.eq_ignore_ascii_case("application/trix")
}

/// Whether a file name like `data.trix` or `data.trix.gz` names a TriX document.
pub fn is_path(path: &std::path::Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    let name = crate::codec::Codec::strip_extension(&name);
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| ext == FILE_EXTENSION)
}

/// A document that is not well-formed XML or not TriX, with the byte offset where the
/// reader noticed.
#[derive(Debug, Clone)]
pub struct TrixError {
    pub message: String,
    pub position: u64,
}

impl std::fmt::Display for TrixError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TriX: {} (at byte {})", self.message, self.position)
    }
}

impl std::error::Error for TrixError {}

impl From<TrixError> for crate::Error {
    fn from(e: TrixError) -> Self {
        crate::Error::RdfParse(e.to_string())
    }
}

/// Where the reader is in the document.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// before the root element
    Outer,
    /// in the root element
    Trix,
    /// in a `<graph>`, before or between its triples
    Graph,
    /// in a `<triple>` (or a triple term nested in one)
    Triple,
    /// after the root element
    Done,
}

/// The namespace of `xml:lang`.
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// The terms of an open `<triple>` stored inline on the stack (no per-triple Vec alloc).
struct Open {
    terms: [Option<Term>; 3],
    len: u8,
}

impl Open {
    #[inline]
    fn new() -> Self {
        Self {
            terms: [None, None, None],
            len: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum NodeTag {
    Uri,
    Id,
    QName,
}

impl NodeTag {
    fn as_str(self) -> &'static str {
        match self {
            NodeTag::Uri => "uri",
            NodeTag::Id => "id",
            NodeTag::QName => "qname",
        }
    }
}

/// Decoded action from a borrowed `Event::Start` so `self.buf` can be reused immediately
/// without calling `event.into_owned()` or allocating tag `String`s.
enum StartAction {
    Trix,
    Graph,
    Triple,
    Node(NodeTag),
    PlainLiteral(Option<String>),
    TypedLiteral(String),
}

/// A reference as it was written. The reader gives each reference in text as an event of
/// its own, between the text before and after it.
fn reference(name: &BytesRef<'_>) -> String {
    format!("&{};", &**name)
}

/// Read a TriX document, calling `sink` with each quad in document order. Relative IRIs
/// are resolved against `base`; without one they are an error. A syntax error stops the
/// read.
pub fn parse<E: From<TrixError>>(
    input: impl BufRead,
    base: Option<&str>,
    mut sink: impl FnMut(Quad) -> Result<(), E>,
) -> Result<(), E> {
    let mut r = Reader::new(input, base)?;
    while let Some(q) = r.next_quad()? {
        sink(q)?;
    }
    Ok(())
}

/// The streaming reader behind [`parse`].
struct Reader<R: BufRead> {
    xml: NsReader<R>,
    buf: Vec<u8>,
    base: Option<oxiri::Iri<String>>,
    state: State,
    graph: Option<GraphName>,
    /// whether the open graph has had a triple (its name must come first)
    graph_has_triples: bool,
    stack: Vec<Open>,
    /// blank node labels that are not valid N-Triples labels, mapped to fresh nodes
    bnodes: FxHashMap<String, BlankNode>,
}

impl<R: BufRead> Reader<R> {
    fn new(input: R, base: Option<&str>) -> Result<Self, TrixError> {
        let mut xml = NsReader::from_reader(input);
        let cfg = xml.config_mut();
        cfg.expand_empty_elements = true;
        cfg.check_end_names = true;
        xml.resolver_mut()
            .set_max_namespace_bindings(oxrdfxml::MAX_NAMESPACE_BINDINGS);
        let base = match base {
            Some(b) => Some(oxiri::Iri::parse(b.to_string()).map_err(|e| TrixError {
                message: format!("invalid base IRI '{b}': {e}"),
                position: 0,
            })?),
            None => None,
        };
        Ok(Reader {
            xml,
            buf: Vec::with_capacity(256),
            base,
            state: State::Outer,
            graph: None,
            graph_has_triples: false,
            stack: Vec::with_capacity(4),
            bnodes: FxHashMap::default(),
        })
    }

    fn err<T>(&self, message: impl Into<String>) -> Result<T, TrixError> {
        Err(TrixError {
            message: message.into(),
            position: self.xml.buffer_position(),
        })
    }

    fn xml_err<T>(&self, e: impl std::fmt::Display) -> Result<T, TrixError> {
        Err(TrixError {
            message: format!("XML error: {e}"),
            position: self.xml.error_position(),
        })
    }

    /// The next quad, or `None` at the end of the document.
    fn next_quad(&mut self) -> Result<Option<Quad>, TrixError> {
        loop {
            self.buf.clear();
            let action = {
                let event = match self.xml.read_event_into(&mut self.buf) {
                    Ok(e) => e,
                    Err(e) => return self.xml_err(e),
                };
                match event {
                    Event::Start(start) => {
                        Some(Self::classify_start(&self.xml, self.state, &start)?)
                    }
                    Event::End(end) => {
                        let end_kind = match end.local_name().as_ref() {
                            "triple" => 1u8,
                            "graph" => 2u8,
                            "trix" | "TriX" => 3u8,
                            _ => 0u8,
                        };
                        if end_kind != 0
                            && let Some(q) = self.end(end_kind)?
                        {
                            return Ok(Some(q));
                        }
                        None
                    }
                    Event::Eof => {
                        return match self.state {
                            State::Done => Ok(None),
                            State::Outer => self.err("no TriX element in the document"),
                            _ => self.err("the document ends inside an element"),
                        };
                    }
                    _ => None,
                }
            };
            if let Some(action) = action {
                self.handle_start(action)?;
            }
        }
    }

    fn classify_start(
        xml: &NsReader<R>,
        state: State,
        start: &quick_xml::events::BytesStart<'_>,
    ) -> Result<StartAction, TrixError> {
        let err = |msg: String| {
            Err(TrixError {
                message: msg,
                position: xml.buffer_position(),
            })
        };
        let xml_err = |e: quick_xml::Error| {
            Err(TrixError {
                message: format!("XML error: {e}"),
                position: xml.error_position(),
            })
        };
        let tag = start.local_name();
        let tag = tag.as_ref();
        match tag {
            "trix" | "TriX" => {
                if state != State::Outer {
                    return err(format!("out of place XML element <{tag}>"));
                }
                Ok(StartAction::Trix)
            }
            "graph" => {
                if state != State::Trix {
                    return err(format!("out of place XML element <{tag}>"));
                }
                Ok(StartAction::Graph)
            }
            "triple" => match state {
                State::Graph | State::Triple => Ok(StartAction::Triple),
                _ => err(format!("out of place XML element <{tag}>")),
            },
            "uri" => Ok(StartAction::Node(NodeTag::Uri)),
            "id" => Ok(StartAction::Node(NodeTag::Id)),
            "qname" => Ok(StartAction::Node(NodeTag::QName)),
            "plainLiteral" => {
                if state == State::Graph {
                    return err("a graph name cannot be a literal".into());
                }
                if state != State::Triple {
                    return err(format!("out of place XML element <{tag}>"));
                }
                let mut lang = None;
                for a in start.attributes() {
                    let a = match a {
                        Ok(a) => a,
                        Err(e) => return xml_err(e.into()),
                    };
                    let key = a.key;
                    if key.as_ref() == "xmlns" || key.as_ref().starts_with("xmlns:") {
                        continue;
                    }
                    let (ns, local) = xml.resolver().resolve_attribute(key);
                    let is_xml_ns = match ns {
                        ResolveResult::Bound(n) => n.as_ref() == XML_NS,
                        ResolveResult::Unbound => false,
                        ResolveResult::Unknown(p) if p == "xml" => true,
                        ResolveResult::Unknown(p) => {
                            return err(format!("undefined namespace prefix '{p}'"));
                        }
                    };
                    if is_xml_ns && local.as_ref() == "lang" {
                        let v = match unescape(&a.value) {
                            Ok(v) => v.into_owned(),
                            Err(e) => {
                                return Err(TrixError {
                                    message: format!("XML error: {e}"),
                                    position: xml.error_position(),
                                });
                            }
                        };
                        lang = Some(v);
                    } else {
                        return err(format!(
                            "unexpected attribute '{}' on <plainLiteral>",
                            local.as_ref()
                        ));
                    }
                }
                Ok(StartAction::PlainLiteral(lang))
            }
            "typedLiteral" => {
                if state == State::Graph {
                    return err("a graph name cannot be a literal".into());
                }
                if state != State::Triple {
                    return err(format!("out of place XML element <{tag}>"));
                }
                let mut datatype: Option<String> = None;
                let mut count = 0usize;
                for a in start.attributes() {
                    let a = match a {
                        Ok(a) => a,
                        Err(e) => return xml_err(e.into()),
                    };
                    let key = a.key;
                    if key.as_ref() == "xmlns" || key.as_ref().starts_with("xmlns:") {
                        continue;
                    }
                    count += 1;
                    if count > 1 {
                        return err("<typedLiteral> takes one attribute, datatype".into());
                    }
                    let (ns, local) = xml.resolver().resolve_attribute(key);
                    let ns_ok = match ns {
                        ResolveResult::Unbound => true,
                        ResolveResult::Bound(n) => n.as_ref() == NAMESPACE,
                        ResolveResult::Unknown(p) if p == "xml" => false,
                        ResolveResult::Unknown(p) => {
                            return err(format!("undefined namespace prefix '{p}'"));
                        }
                    };
                    if local.as_ref() == "datatype" && ns_ok {
                        let v = match unescape(&a.value) {
                            Ok(v) => v.into_owned(),
                            Err(e) => {
                                return Err(TrixError {
                                    message: format!("XML error: {e}"),
                                    position: xml.error_position(),
                                });
                            }
                        };
                        datatype = Some(v);
                    } else {
                        return err(format!(
                            "unexpected attribute '{}' on <typedLiteral>",
                            local.as_ref()
                        ));
                    }
                }
                let Some(datatype) = datatype else {
                    return err("<typedLiteral> without a datatype attribute".into());
                };
                Ok(StartAction::TypedLiteral(datatype))
            }
            other => err(format!("unrecognized XML element <{other}>")),
        }
    }

    fn handle_start(&mut self, action: StartAction) -> Result<(), TrixError> {
        match action {
            StartAction::Trix => {
                self.state = State::Trix;
            }
            StartAction::Graph => {
                self.state = State::Graph;
                self.graph = None;
                self.graph_has_triples = false;
            }
            StartAction::Triple => match self.state {
                State::Graph => {
                    self.state = State::Triple;
                    self.graph_has_triples = true;
                    self.stack.push(Open::new());
                }
                State::Triple => {
                    self.check_room()?;
                    if self.stack.len() > crate::nesting::MAX_TRIPLE_TERMS {
                        return self.err(format!(
                            "triple terms nested deeper than {}",
                            crate::nesting::MAX_TRIPLE_TERMS
                        ));
                    }
                    self.stack.push(Open::new());
                }
                _ => return self.err("out of place XML element <triple>"),
            },
            StartAction::Node(kind) => {
                let term = self.node(kind)?;
                match self.state {
                    State::Graph => {
                        if self.graph.is_some() {
                            return self.err("duplicate graph name");
                        }
                        if self.graph_has_triples {
                            return self.err("a graph name must come before the graph's triples");
                        }
                        self.graph = Some(match term {
                            Term::NamedNode(n) => GraphName::NamedNode(n),
                            Term::BlankNode(b) => GraphName::BlankNode(b),
                            _ => unreachable!("node() gives IRIs and blank nodes"),
                        });
                    }
                    State::Triple => self.push(term)?,
                    _ => {
                        return self.err(format!("out of place XML element <{}>", kind.as_str()));
                    }
                }
            }
            StartAction::PlainLiteral(lang) => {
                let lex = self.text("plainLiteral")?;
                let lit = match lang {
                    None => Literal::new_simple_literal(lex),
                    Some(l) if l.is_empty() => Literal::new_simple_literal(lex),
                    Some(l) => self.lang_literal(lex, &l)?,
                };
                self.push(Term::Literal(lit))?;
            }
            StartAction::TypedLiteral(datatype) => {
                let trimmed = datatype.trim();
                let datatype = if fast_valid_strict_iri(trimmed) {
                    NamedNode::new_unchecked(trimmed)
                } else {
                    match NamedNode::new(trimmed) {
                        Ok(d) => d,
                        Err(e) => {
                            return self.err(format!("invalid datatype IRI '{datatype}': {e}"));
                        }
                    }
                };
                if datatype == rdf::LANG_STRING || datatype == rdf::DIR_LANG_STRING {
                    return self.err(format!(
                        "a <typedLiteral> cannot have the datatype {datatype}: use <plainLiteral xml:lang=\"…\">"
                    ));
                }
                let lex = if datatype == rdf::XML_LITERAL {
                    self.raw_xml()?
                } else {
                    self.text("typedLiteral")?
                };
                let lit = if datatype == xsd::STRING {
                    Literal::new_simple_literal(lex)
                } else {
                    Literal::new_typed_literal(lex, datatype)
                };
                self.push(Term::Literal(lit))?;
            }
        }
        Ok(())
    }

    /// Fail early when the innermost open triple already has its three terms.
    #[inline]
    fn check_room(&self) -> Result<(), TrixError> {
        if self.stack.last().is_some_and(|o| o.len >= 3) {
            return self.err("too many terms for a triple");
        }
        Ok(())
    }

    #[inline]
    fn push(&mut self, t: Term) -> Result<(), TrixError> {
        self.check_room()?;
        let open = self.stack.last_mut().expect("in a triple");
        open.terms[open.len as usize] = Some(t);
        open.len += 1;
        Ok(())
    }

    fn end(&mut self, kind: u8) -> Result<Option<Quad>, TrixError> {
        match kind {
            1 => {
                let mut open = self.stack.pop().expect("a <triple> is open");
                let n = open.len as usize;
                if n < 3 {
                    let count = ["zero", "one", "two"][n];
                    return self.err(format!("too few terms ({count}) for a triple"));
                }
                let s = open.terms[0].take().unwrap();
                let p = open.terms[1].take().unwrap();
                let o = open.terms[2].take().unwrap();
                let subject = match s {
                    Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
                    Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
                    Term::Literal(_) => return self.err("the subject of a triple is a literal"),
                    Term::Triple(_) => {
                        return self.err("the subject of a triple is a triple term");
                    }
                };
                let predicate = match p {
                    Term::NamedNode(n) => n,
                    Term::Literal(_) => return self.err("the predicate of a triple is a literal"),
                    _ => return self.err("the predicate of a triple must be an IRI"),
                };
                let t = Triple::new(subject, predicate, o);
                if let Some(outer) = self.stack.last_mut() {
                    outer.terms[outer.len as usize] = Some(Term::Triple(Box::new(t)));
                    outer.len += 1;
                    return Ok(None);
                }
                self.state = State::Graph;
                let g = self.graph.clone().unwrap_or(GraphName::DefaultGraph);
                Ok(Some(Quad::new(t.subject, t.predicate, t.object, g)))
            }
            2 => {
                self.state = State::Trix;
                self.graph = None;
                Ok(None)
            }
            3 => {
                self.state = State::Done;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// The text content of the element just started, up to its end tag. Elements inside
    /// it are an error; comments and processing instructions are skipped.
    fn text(&mut self, tag: &str) -> Result<String, TrixError> {
        let mut out = String::new();
        loop {
            self.buf.clear();
            let event = match self.xml.read_event_into(&mut self.buf) {
                Ok(e) => e,
                Err(e) => return self.xml_err(e),
            };
            match event {
                Event::Text(t) => out.push_str(&t),
                Event::GeneralRef(name) => match unescape(&reference(&name)) {
                    Ok(s) => out.push_str(&s),
                    Err(e) => return self.xml_err(e),
                },
                Event::CData(c) => out.push_str(&c),
                Event::End(_) => return Ok(out),
                Event::Start(s) => {
                    let inner = s.local_name().as_ref().to_string();
                    return self.err(format!("unexpected element <{inner}> inside <{tag}>"));
                }
                Event::Eof => return self.err(format!("the document ends inside <{tag}>")),
                _ => {}
            }
        }
    }

    /// The raw XML content of the element just started, up to its end tag: the lexical
    /// form of an `rdf:XMLLiteral`.
    fn raw_xml(&mut self) -> Result<String, TrixError> {
        let mut out = String::new();
        let mut depth = 0usize;
        loop {
            self.buf.clear();
            let event = match self.xml.read_event_into(&mut self.buf) {
                Ok(e) => e,
                Err(e) => return self.xml_err(e),
            };
            match event {
                Event::Start(s) => {
                    depth += 1;
                    out.push('<');
                    out.push_str(&s);
                    out.push('>');
                }
                Event::End(e) => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    out.push_str("</");
                    out.push_str(&e);
                    out.push('>');
                }
                Event::Text(t) => out.push_str(&t),
                Event::GeneralRef(name) => out.push_str(&reference(&name)),
                Event::CData(c) => {
                    out.push_str("<![CDATA[");
                    out.push_str(&c);
                    out.push_str("]]>");
                }
                Event::Comment(c) => {
                    out.push_str("<!--");
                    out.push_str(&c);
                    out.push_str("-->");
                }
                Event::PI(p) => {
                    out.push_str("<?");
                    out.push_str(&p);
                    out.push_str("?>");
                }
                Event::Eof => return self.err("the document ends inside <typedLiteral>"),
                _ => {}
            }
        }
        Ok(out)
    }

    /// An `<uri>`, `<qname>` or `<id>` element just started, read to its end.
    fn node(&mut self, kind: NodeTag) -> Result<Term, TrixError> {
        let text = self.text(kind.as_str())?;
        let text = text.trim();
        match kind {
            NodeTag::Uri => Ok(Term::NamedNode(self.iri(text)?)),
            NodeTag::QName => {
                // the local part may hold more colons
                let Some((prefix, local)) = text.split_once(':') else {
                    return self.err(format!("expected ':' in the prefixed name '{text}'"));
                };
                let probe = format!("{prefix}:x");
                let (ns, _) = self.xml.resolver().resolve(QName(&probe), false);
                let ns = match ns {
                    ResolveResult::Bound(ns) => ns.as_ref().to_string(),
                    _ => return self.err(format!("undefined namespace prefix '{prefix}'")),
                };
                Ok(Term::NamedNode(self.iri(&format!("{ns}{local}"))?))
            }
            NodeTag::Id => {
                if text.is_empty() {
                    return self.err("an empty blank node label");
                }
                Ok(Term::BlankNode(match BlankNode::new(text) {
                    Ok(b) => b,
                    Err(_) => self.bnodes.entry(text.to_string()).or_default().clone(),
                }))
            }
        }
    }

    #[inline]
    fn iri(&self, text: &str) -> Result<NamedNode, TrixError> {
        if self.base.is_none() && fast_valid_strict_iri(text) {
            return Ok(NamedNode::new_unchecked(text));
        }
        let resolved = match &self.base {
            Some(b) => {
                if fast_valid_strict_iri(text) && !text.contains("/.") {
                    return Ok(NamedNode::new_unchecked(text));
                }
                b.resolve(text).map(oxiri::Iri::into_inner)
            }
            None => oxiri::Iri::parse(text.to_string()).map(oxiri::Iri::into_inner),
        };
        match resolved {
            Ok(iri) => Ok(NamedNode::new_unchecked(iri)),
            Err(e) => self.err(format!("invalid IRI '{text}': {e}")),
        }
    }

    fn lang_literal(&self, lex: String, tag: &str) -> Result<Literal, TrixError> {
        if fast_valid_lang_tag(tag) {
            return Ok(Literal::new_language_tagged_literal_unchecked(lex, tag));
        }
        let r = match tag.split_once("--") {
            Some((lang, dir)) => {
                let dir = match dir.to_ascii_lowercase().as_str() {
                    "ltr" => BaseDirection::Ltr,
                    "rtl" => BaseDirection::Rtl,
                    _ => return self.err(format!("invalid base direction in '{tag}'")),
                };
                if fast_valid_lang_tag(lang) {
                    return Ok(Literal::new_directional_language_tagged_literal_unchecked(
                        lex, lang, dir,
                    ));
                }
                Literal::new_directional_language_tagged_literal(lex, lang, dir)
            }
            None => Literal::new_language_tagged_literal(lex, tag),
        };
        match r {
            Ok(l) => Ok(l),
            Err(e) => self.err(format!("invalid language tag '{tag}': {e}")),
        }
    }
}

// ------------------------------------------------------------------ writer ------

/// The state of a TriX serialization, writing to a writer passed to each call (for
/// writers that own their output elsewhere). [`TrixWriter`] owns its writer.
#[derive(Default)]
pub struct TrixSerializer {
    started: bool,
    /// the graph of the open `<graph>` element
    open: Option<GraphName>,
}

impl TrixSerializer {
    pub fn new() -> Self {
        Self::default()
    }

    fn start(&mut self, w: &mut impl Write) -> io::Result<()> {
        if !self.started {
            self.started = true;
            writeln!(w, "<trix xmlns=\"{NAMESPACE}\">")?;
        }
        Ok(())
    }

    /// Write a quad. Consecutive quads of one graph share a `<graph>` element.
    pub fn quad(&mut self, w: &mut impl Write, q: QuadRef<'_>) -> io::Result<()> {
        self.start(w)?;
        if self
            .open
            .as_ref()
            .is_some_and(|g| g.as_ref() != q.graph_name)
        {
            w.write_all(b"  </graph>\n")?;
            self.open = None;
        }
        if self.open.is_none() {
            w.write_all(b"  <graph>\n")?;
            match q.graph_name {
                GraphNameRef::DefaultGraph => {}
                GraphNameRef::NamedNode(n) => write_node(w, 4, TermRef::NamedNode(n))?,
                GraphNameRef::BlankNode(b) => write_node(w, 4, TermRef::BlankNode(b))?,
            }
            self.open = Some(q.graph_name.into_owned());
        }
        write_triple(w, 4, TripleRef::new(q.subject, q.predicate, q.object))
    }

    /// Write a triple of the default graph.
    pub fn triple(&mut self, w: &mut impl Write, t: TripleRef<'_>) -> io::Result<()> {
        self.quad(w, t.in_graph(GraphNameRef::DefaultGraph))
    }

    /// Close the open elements. A document without quads is an empty `<trix>`.
    pub fn finish(&mut self, w: &mut impl Write) -> io::Result<()> {
        self.start(w)?;
        if self.open.take().is_some() {
            w.write_all(b"  </graph>\n")?;
        }
        w.write_all(b"</trix>\n")
    }
}

/// A TriX writer that owns its output.
pub struct TrixWriter<W: Write> {
    w: io::BufWriter<W>,
    ser: TrixSerializer,
}

impl<W: Write> TrixWriter<W> {
    pub fn new(w: W) -> Self {
        TrixWriter {
            w: io::BufWriter::with_capacity(64 << 10, w),
            ser: TrixSerializer::new(),
        }
    }

    pub fn quad<'a>(&mut self, q: impl Into<QuadRef<'a>>) -> io::Result<()> {
        self.ser.quad(&mut self.w, q.into())
    }

    pub fn triple<'a>(&mut self, t: impl Into<TripleRef<'a>>) -> io::Result<()> {
        self.ser.triple(&mut self.w, t.into())
    }

    /// End the document and flush; returns the writer.
    pub fn finish(mut self) -> io::Result<W> {
        self.ser.finish(&mut self.w)?;
        self.w.flush()?;
        self.w.into_inner().map_err(|e| e.into_error())
    }
}

fn indent(w: &mut impl Write, n: usize) -> io::Result<()> {
    const SPACES: &[u8] = b"                                                                ";
    let mut n = n;
    while n > 0 {
        let k = n.min(SPACES.len());
        w.write_all(&SPACES[..k])?;
        n -= k;
    }
    Ok(())
}

fn write_triple(w: &mut impl Write, depth: usize, t: TripleRef<'_>) -> io::Result<()> {
    indent(w, depth)?;
    w.write_all(b"<triple>\n")?;
    write_node(w, depth + 2, t.subject.into())?;
    write_node(w, depth + 2, t.predicate.into())?;
    write_node(w, depth + 2, t.object)?;
    indent(w, depth)?;
    w.write_all(b"</triple>\n")
}

fn write_node(w: &mut impl Write, depth: usize, t: TermRef<'_>) -> io::Result<()> {
    match t {
        TermRef::NamedNode(n) => {
            indent(w, depth)?;
            w.write_all(b"<uri>")?;
            escape_text(w, n.as_str())?;
            w.write_all(b"</uri>\n")
        }
        TermRef::BlankNode(b) => {
            indent(w, depth)?;
            w.write_all(b"<id>")?;
            escape_text(w, b.as_str())?;
            w.write_all(b"</id>\n")
        }
        TermRef::Literal(l) => {
            indent(w, depth)?;
            if let Some(lang) = l.language() {
                w.write_all(b"<plainLiteral xml:lang=\"")?;
                escape_attribute(w, lang)?;
                match l.direction() {
                    Some(BaseDirection::Ltr) => w.write_all(b"--ltr")?,
                    Some(BaseDirection::Rtl) => w.write_all(b"--rtl")?,
                    None => {}
                }
                w.write_all(b"\">")?;
                escape_text(w, l.value())?;
                w.write_all(b"</plainLiteral>\n")
            } else if l.datatype() == xsd::STRING {
                w.write_all(b"<plainLiteral>")?;
                escape_text(w, l.value())?;
                w.write_all(b"</plainLiteral>\n")
            } else {
                w.write_all(b"<typedLiteral datatype=\"")?;
                escape_attribute(w, l.datatype().as_str())?;
                w.write_all(b"\">")?;
                if l.datatype() == rdf::XML_LITERAL && is_xml_content(l.value()) {
                    // well-formed XML content is written as XML, as Jena does
                    w.write_all(l.value().as_bytes())?;
                } else {
                    escape_text(w, l.value())?;
                }
                w.write_all(b"</typedLiteral>\n")
            }
        }
        TermRef::Triple(t) => write_triple(w, depth, t.as_ref()),
    }
}

/// Whether `s` is well-formed XML content (balanced elements, valid references).
fn is_xml_content(s: &str) -> bool {
    let doc = format!("<x>{s}</x>");
    let mut r = quick_xml::Reader::from_str(&doc);
    r.config_mut().check_end_names = true;
    let mut depth = 0i64;
    loop {
        match r.read_event() {
            Ok(Event::Start(_)) => depth += 1,
            Ok(Event::End(_)) => depth -= 1,
            Ok(Event::GeneralRef(name)) => {
                if unescape(&reference(&name)).is_err() {
                    return false;
                }
            }
            Ok(Event::Eof) => return depth == 0,
            Ok(Event::Decl(_) | Event::DocType(_)) => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
}

fn forbidden_error(c: char) -> io::Error {
    crate::Unrepresentable::error(
        io::ErrorKind::InvalidData,
        format!(
            "TriX (XML 1.0) cannot hold the character U+{:04X}",
            c as u32
        ),
    )
}

fn escape_text(w: &mut impl Write, s: &str) -> io::Result<()> {
    let bytes = s.as_bytes();
    // Fast path: scan bytes directly; only special ASCII or 0xEF (lead of U+FFFE/U+FFFF)
    // can need escaping or rejection.
    let mut i = 0;
    let mut last = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b >= 0x20 && b != b'&' && b != b'<' && b != b'>' && b != 0xEF {
            i += 1;
            continue;
        }
        if b == 0xEF {
            // Check only for U+FFFE (EF BF BE) and U+FFFF (EF BF BF).
            if i + 2 < bytes.len()
                && bytes[i + 1] == 0xBF
                && (bytes[i + 2] == 0xBE || bytes[i + 2] == 0xBF)
            {
                let c = if bytes[i + 2] == 0xBE {
                    '\u{FFFE}'
                } else {
                    '\u{FFFF}'
                };
                return Err(forbidden_error(c));
            }
            i += 1;
            continue;
        }
        let rep: &[u8] = match b {
            b'&' => b"&amp;",
            b'<' => b"&lt;",
            b'>' => b"&gt;",
            // a literal carriage return would read back as a line feed
            b'\r' => b"&#13;",
            b'\t' | b'\n' => {
                i += 1;
                continue;
            }
            _ => return Err(forbidden_error(b as char)),
        };
        if last < i {
            w.write_all(&bytes[last..i])?;
        }
        w.write_all(rep)?;
        i += 1;
        last = i;
    }
    if last < bytes.len() {
        w.write_all(&bytes[last..])?;
    }
    Ok(())
}

fn escape_attribute(w: &mut impl Write, s: &str) -> io::Result<()> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut last = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b >= 0x20 && b != b'&' && b != b'<' && b != b'>' && b != b'"' && b != 0xEF {
            i += 1;
            continue;
        }
        if b == 0xEF {
            if i + 2 < bytes.len()
                && bytes[i + 1] == 0xBF
                && (bytes[i + 2] == 0xBE || bytes[i + 2] == 0xBF)
            {
                let c = if bytes[i + 2] == 0xBE {
                    '\u{FFFE}'
                } else {
                    '\u{FFFF}'
                };
                return Err(forbidden_error(c));
            }
            i += 1;
            continue;
        }
        let rep: &[u8] = match b {
            b'&' => b"&amp;",
            b'<' => b"&lt;",
            b'>' => b"&gt;",
            b'"' => b"&quot;",
            b'\r' => b"&#13;",
            b'\n' => b"&#10;",
            b'\t' => b"&#9;",
            _ => return Err(forbidden_error(b as char)),
        };
        if last < i {
            w.write_all(&bytes[last..i])?;
        }
        w.write_all(rep)?;
        i += 1;
        last = i;
    }
    if last < bytes.len() {
        w.write_all(&bytes[last..])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
