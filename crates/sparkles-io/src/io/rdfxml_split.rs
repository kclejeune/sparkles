//! Cutting an RDF/XML document between the top-level elements of its `rdf:RDF` root, so
//! that the pieces can be parsed on several threads.
//!
//! Each piece is the document's prolog and root start tag, a run of the root's children
//! and the root's end tag, so it is a document of its own that declares the same
//! namespaces, base and language. The pieces are read from the document in place. Their
//! parsers share the entities that the prolog declares and one budget for expanding them,
//! which holds for the whole document whatever the number of pieces. A piece parses to the
//! triples that the run gives in the whole document, since RDF/XML ties a triple to the
//! elements around it and to the root's attributes only. `rdf:nodeID` labels are kept as
//! written, so references between pieces hold. Two things span the document. The check
//! that an `rdf:ID` is used once holds across the pieces, since their parsers share the
//! identifiers they read. The order of the triples is kept by a caller that joins the
//! pieces in order.
//!
//! [`Pieces`] cuts a document in memory, and `rdfxml_stream` cuts one as it is read.
//!
//! The scanner reads the markup of well-formed XML: the prolog with its document type
//! declaration, comments, CDATA sections, processing instructions and quoted attribute
//! values, and counts the depth of the elements. Anything it does not expect at the top
//! level, such as text beside the root's children, an end tag that does not close the
//! root last or content after the root, refuses the cut. A malformed element inside a
//! piece makes that piece fail to parse with the error that the whole document gives,
//! provided that the pieces before it parse. A caller that collects the triples can also
//! parse the whole document as one when a piece fails.

use std::io::Read;

/// A document cut into pieces, with the parser of each.
pub(super) struct Pieces<'a> {
    doc: &'a [u8],
    split: Split,
    fragments: oxrdfxml::RdfXmlFragments,
}

impl<'a> Pieces<'a> {
    /// Cut `doc` into at most `n` pieces, or `None` when it has to be parsed as one,
    /// which includes a prolog or root start tag that `parser` refuses.
    pub(super) fn cut(parser: oxrdfxml::RdfXmlParser, doc: &'a [u8], n: usize) -> Option<Self> {
        let split = split(doc, n)?;
        let fragments = parser
            .for_fragments(&doc[..split.head], split.runs.len())
            .ok()?;
        Some(Pieces {
            doc,
            split,
            fragments,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.split.runs.len()
    }

    /// The `i`th piece as a document.
    pub(super) fn reader(&self, i: usize) -> impl Read + use<'a> {
        self.split.piece(self.doc, i)
    }

    /// The run of children in the `i`th piece, and the piece's share of the document's
    /// bytes. The first piece has the head in its share and the last one has the end, so
    /// the shares sum to the length of the document although each piece reads the head.
    pub(super) fn share(&self, i: usize) -> (&'a [u8], usize) {
        let (start, end) = self.split.runs[i];
        let from = if i == 0 { 0 } else { start };
        let to = if i + 1 == self.len() {
            self.doc.len()
        } else {
            end
        };
        (&self.doc[start..end], to - from)
    }

    /// What the parsers of the pieces share. The fragment at an index is the piece there.
    pub(super) fn fragments(&self) -> &oxrdfxml::RdfXmlFragments {
        &self.fragments
    }
}

/// A document cut into pieces: the bytes before the root's children, the ranges of the
/// runs of children, and where the root's end tag starts.
struct Split {
    head: usize,
    runs: Vec<(usize, usize)>,
    end: usize,
}

/// The longest prolog and root start tag of a document that is cut, since each piece
/// reads them again.
pub(super) const MAX_HEAD: usize = 256 << 10;

/// The end of a piece that is not the last one.
pub(super) const ROOT_END: &[u8] = b"</rdf:RDF>";

const RDF_NS: &[u8] = b"http://www.w3.org/1999/02/22-rdf-syntax-ns#";

impl Split {
    /// The `i`th piece: the head, a run and an end tag, with the document's own end on
    /// the last one.
    fn piece<'a>(&self, doc: &'a [u8], i: usize) -> impl Read + use<'a> {
        let (start, end) = self.runs[i];
        let tail: &'a [u8] = if i + 1 == self.runs.len() {
            &doc[self.end..]
        } else {
            ROOT_END
        };
        let (head, run): (&'a [u8], &'a [u8]) = (&doc[..self.head], &doc[start..end]);
        head.chain(run).chain(tail)
    }
}

/// Cut `doc` into at most `n` pieces of whole top-level elements, or `None` when the
/// document is not one the scanner can cut or has fewer than two pieces.
fn split(doc: &[u8], n: usize) -> Option<Split> {
    if n < 2 {
        return None;
    }
    let head = head(doc)?;
    // runs of about equal size, cut after whole elements
    let size = (doc.len() - head).div_ceil(n);
    let mut runs = Vec::with_capacity(n);
    let mut start = head;
    // whether an element ends after `start`
    let mut open = false;
    let mut s = Scanner::new(doc, head, 0);
    let end = loop {
        match s.child() {
            Child::Element if s.i - start >= size => {
                runs.push((start, s.i));
                start = s.i;
                open = false;
            }
            Child::Element => open = true,
            Child::End => {
                let at = s.i;
                if s.end_tag()? != b"rdf:RDF" {
                    return None;
                }
                break at;
            }
            Child::More | Child::Other => return None,
        }
    };
    // after the root, only white space, comments and processing instructions
    loop {
        s.space();
        if s.i == doc.len() {
            break;
        }
        match s.peek_markup()? {
            Markup::Comment => s.comment()?,
            Markup::Pi => s.pi()?,
            _ => return None,
        }
    }
    // the rest up to the root's end tag: a run of its own when it holds an element, else
    // the end of the last run
    match runs.last_mut() {
        Some(last) if !open => last.1 = end,
        _ => runs.push((start, end)),
    }
    (runs.len() >= 2).then_some(Split { head, runs, end })
}

/// The length of the prolog and the root start tag of `doc`, or `None` when the document is
/// not one that can be cut or the two take more than [`MAX_HEAD`].
pub(super) fn head(doc: &[u8]) -> Option<usize> {
    let mut s = Scanner::new(doc, 0, 0);
    s.prolog()?;
    // the root start tag: rdf:RDF with the RDF namespace bound to rdf
    let (name, attrs, empty) = s.start_tag()?;
    if name != b"rdf:RDF"
        || empty
        || !attrs
            .iter()
            .any(|(k, v)| *k == b"xmlns:rdf" && *v == RDF_NS)
    {
        return None;
    }
    // every piece reads the root, which would use the identifier again
    if attrs.iter().any(|(k, _)| is_id(k)) {
        return None;
    }
    (s.i <= MAX_HEAD).then_some(s.i)
}

const RDF_ID: &[u8] = b"http://www.w3.org/1999/02/22-rdf-syntax-ns#ID";

/// Whether an attribute with this name is `rdf:ID` in some scope of namespaces.
///
/// The parser joins the namespace and the local name, whatever is after the first colon,
/// and expands the references of the two together. The local name may therefore be any end
/// of the IRI, such as `D` in a namespace that ends in `#I`. One with a reference, which is
/// not a name in XML, is taken for `rdf:ID` too. The parser ignores names that start with
/// `xml`.
fn is_id(name: &[u8]) -> bool {
    if name.starts_with(b"xml") {
        return false;
    }
    let local = memchr::memchr(b':', name).map_or(name, |colon| &name[colon + 1..]);
    RDF_ID.ends_with(local) || memchr::memchr2(b'&', b';', local).is_some()
}

enum Markup {
    Start,
    End,
    Comment,
    Pi,
    Cdata,
    Doctype,
    Text,
}

/// What the scanner finds next among the children of the root.
pub(super) enum Child {
    /// an element, which ends at the scanner's position
    Element,
    /// an end tag that closes no child, at the scanner's position
    End,
    /// the end of the bytes, before the next child ends
    More,
    /// markup or text that does not belong there, at the scanner's position
    Other,
}

pub(super) struct Scanner<'a> {
    b: &'a [u8],
    /// the position, from which a scanner of more bytes can go on after [`Child::More`]
    pub(super) i: usize,
    /// how many elements are open below the root
    pub(super) depth: usize,
}

type Attrs<'a> = Vec<(&'a [u8], &'a [u8])>;

impl<'a> Scanner<'a> {
    pub(super) fn new(b: &'a [u8], i: usize, depth: usize) -> Self {
        Scanner { b, i, depth }
    }

    fn rest(&self) -> &'a [u8] {
        &self.b[self.i.min(self.b.len())..]
    }

    fn space(&mut self) {
        while self
            .b
            .get(self.i)
            .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
        {
            self.i += 1;
        }
    }

    /// Move past the next `pat`, or fail.
    fn past(&mut self, pat: &[u8]) -> Option<()> {
        let at = memchr::memmem::find(self.rest(), pat)?;
        self.i += at + pat.len();
        Some(())
    }

    /// The kind of the markup here, or `None` at the end of the bytes or when there are too
    /// few left to tell.
    fn peek_markup(&self) -> Option<Markup> {
        const COMMENT: &[u8] = b"<!--";
        const CDATA: &[u8] = b"<![CDATA[";
        let r = self.rest();
        if *r.first()? != b'<' {
            return Some(Markup::Text);
        }
        Some(match *r.get(1)? {
            b'!' if r.starts_with(COMMENT) => Markup::Comment,
            b'!' if r.starts_with(CDATA) => Markup::Cdata,
            b'!' if COMMENT.starts_with(r) || CDATA.starts_with(r) => return None,
            b'!' => Markup::Doctype,
            b'?' => Markup::Pi,
            b'/' => Markup::End,
            _ => Markup::Start,
        })
    }

    fn comment(&mut self) -> Option<()> {
        self.i += 4;
        self.past(b"-->")
    }

    fn pi(&mut self) -> Option<()> {
        self.i += 2;
        self.past(b"?>")
    }

    fn cdata(&mut self) -> Option<()> {
        self.i += 9;
        self.past(b"]]>")
    }

    /// The XML declaration, comments, processing instructions and the document type
    /// declaration before the root, which is next.
    fn prolog(&mut self) -> Option<()> {
        if self.rest().starts_with(b"\xEF\xBB\xBF") {
            self.i += 3;
        }
        loop {
            self.space();
            match self.peek_markup()? {
                Markup::Comment => self.comment()?,
                Markup::Pi => self.pi()?,
                Markup::Doctype => self.doctype()?,
                Markup::Start => return Some(()),
                _ => return None,
            }
        }
    }

    /// `<!DOCTYPE …>`, with an internal subset in brackets whose declarations may quote
    /// `>` and `]`.
    fn doctype(&mut self) -> Option<()> {
        if !self.rest().starts_with(b"<!DOCTYPE") {
            return None;
        }
        self.i += 9;
        let mut subset = false;
        loop {
            let c = *self.b.get(self.i)?;
            match c {
                b'"' | b'\'' => {
                    self.i += 1;
                    self.past(&[c])?;
                    continue;
                }
                b'[' if !subset => subset = true,
                b']' if subset => subset = false,
                b'<' if subset && self.rest().starts_with(b"<!--") => {
                    self.comment()?;
                    continue;
                }
                b'>' if !subset => {
                    self.i += 1;
                    return Some(());
                }
                _ => {}
            }
            self.i += 1;
        }
    }

    /// A start tag of an element under the root, past its `>`: whether it is empty
    /// (`/>`), or `None` when it is not closed.
    fn tag(&mut self) -> Option<bool> {
        loop {
            let at = memchr::memchr3(b'>', b'"', b'\'', self.rest())?;
            let c = self.b[self.i + at];
            self.i += at + 1;
            if c == b'>' {
                return Some(self.b[self.i - 2] == b'/');
            }
            self.past(&[c])?;
        }
    }

    /// A start tag: its name, its attributes and whether it is empty (`/>`).
    fn start_tag(&mut self) -> Option<(&'a [u8], Attrs<'a>, bool)> {
        self.i += 1;
        let name = self.name()?;
        let mut attrs = Vec::new();
        loop {
            self.space();
            match *self.b.get(self.i)? {
                b'>' => {
                    self.i += 1;
                    return Some((name, attrs, false));
                }
                b'/' if self.b.get(self.i + 1) == Some(&b'>') => {
                    self.i += 2;
                    return Some((name, attrs, true));
                }
                _ => {
                    let k = self.name()?;
                    self.space();
                    if self.b.get(self.i) != Some(&b'=') {
                        return None;
                    }
                    self.i += 1;
                    self.space();
                    let q = *self.b.get(self.i)?;
                    if q != b'"' && q != b'\'' {
                        return None;
                    }
                    self.i += 1;
                    let len = memchr::memchr(q, self.rest())?;
                    let v = &self.b[self.i..self.i + len];
                    self.i += len + 1;
                    attrs.push((k, v));
                }
            }
        }
    }

    fn end_tag(&mut self) -> Option<&'a [u8]> {
        self.i += 2;
        let name = self.name()?;
        self.space();
        if self.b.get(self.i) != Some(&b'>') {
            return None;
        }
        self.i += 1;
        Some(name)
    }

    fn name(&mut self) -> Option<&'a [u8]> {
        let start = self.i;
        while self.b.get(self.i).is_some_and(|&c| {
            !matches!(
                c,
                b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/' | b'=' | b'<' | b'"' | b'\''
            )
        }) {
            self.i += 1;
        }
        (self.i > start).then(|| &self.b[start..self.i])
    }

    /// Move past the next child of the root, by the depth of the tags. With too few bytes
    /// the scanner stays before the markup that is cut off, however deep in a child.
    pub(super) fn child(&mut self) -> Child {
        loop {
            if self.depth == 0 {
                self.space();
            } else {
                // text up to the next markup
                match memchr::memchr(b'<', self.rest()) {
                    Some(n) => self.i += n,
                    None => self.i = self.b.len(),
                }
            }
            let at = self.i;
            let Some(markup) = self.peek_markup() else {
                return Child::More;
            };
            let ends_child = match markup {
                Markup::Comment => self.comment().map(|()| false),
                Markup::Pi => self.pi().map(|()| false),
                Markup::Cdata if self.depth > 0 => self.cdata().map(|()| false),
                Markup::End if self.depth == 0 => return Child::End,
                Markup::End => self.past(b">").map(|()| {
                    self.depth -= 1;
                    self.depth == 0
                }),
                Markup::Start => self.tag().map(|empty| {
                    self.depth += usize::from(!empty);
                    self.depth == 0
                }),
                Markup::Cdata | Markup::Doctype | Markup::Text => return Child::Other,
            };
            match ends_child {
                Some(true) => return Child::Element,
                Some(false) => {}
                None => {
                    self.i = at;
                    return Child::More;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"<?xml version="1.0"?>
<!DOCTYPE rdf:RDF [
  <!ENTITY obo "http://purl.obolibrary.org/obo/" >
  <!-- a comment with ] and > -->
]>
<rdf:RDF xmlns="http://ex.org/#" xml:base="http://ex.org/" xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:owl="http://www.w3.org/2002/07/owl#">
  <owl:Ontology rdf:about=""/>
  <!-- between > elements -->
  <owl:Class rdf:about="&obo;A"><rdf:type rdf:nodeID="n1"/></owl:Class>
  <owl:Class rdf:about="B">
    <x xml:lang="en">a &lt; b > c <![CDATA[ </owl:Class> ]]></x>
    <y rdf:parseType="Literal"><p>text <b>bold</b></p></y>
  </owl:Class>
  <?pi data > ?>
  <rdf:Description rdf:nodeID="n1"><owl:sameAs rdf:resource="C"/></rdf:Description>
</rdf:RDF>
<!-- after -->
"#;

    #[test]
    fn a_document_cuts_between_top_level_elements() {
        let doc = DOC.as_bytes();
        let s = split(doc, 3).expect("a cut");
        assert!((2..=3).contains(&s.runs.len()));
        for i in 0..s.runs.len() {
            let mut p = String::new();
            s.piece(doc, i).read_to_string(&mut p).unwrap();
            assert!(p.starts_with("<?xml"), "{p}");
            assert!(p.trim_end().ends_with("</rdf:RDF>") || p.ends_with("<!-- after -->\n"));
        }
        // the runs cover the children once, in order
        let joined: Vec<u8> = s
            .runs
            .iter()
            .flat_map(|&(a, b)| doc[a..b].to_vec())
            .collect();
        assert_eq!(&joined[..], &doc[s.head..s.end]);
    }

    #[test]
    fn what_the_scanner_does_not_expect_is_not_cut() {
        let refused = [
            DOC.replace("xml:base=", "rdf:ID=\"root\" xml:base="),
            DOC.replace("xml:base=", "r:ID\n =\r\"root\" xml:base="),
            DOC.replace("<rdf:RDF ", "<RDF ")
                .replace("</rdf:RDF>", "</RDF>"),
            DOC.replace("<!-- after -->", "<x/>"),
            DOC.replace("</rdf:RDF>", ""),
            DOC.replace("<!-- between > elements -->", "text"),
            DOC.replace(
                "xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"",
                "xmlns:rdf=\"http://ex.org/other#\"",
            ),
        ];
        for d in &refused {
            assert_ne!(d, DOC);
            assert!(split(d.as_bytes(), 3).is_none(), "{d}");
        }
        assert!(split(DOC.as_bytes(), 1).is_none());
        // the pieces share the identifiers of the children
        let id = DOC.replace("rdf:about=\"B\"", "rdf:ID=\"B\"");
        assert!(split(id.as_bytes(), 3).is_some());
        // a long prolog would be read again for each piece
        let long = DOC.replace("a comment with", &"x".repeat(MAX_HEAD));
        assert!(split(long.as_bytes(), 3).is_none());
    }

    /// The triples with their blank nodes named by first appearance, which two parses
    /// of one document share whatever labels the parser gave its anonymous nodes.
    fn canonical(ts: &[oxrdf::Triple]) -> Vec<String> {
        let mut names = std::collections::HashMap::new();
        let mut name = |b: &oxrdf::BlankNode| {
            let n = names.len();
            names.entry(b.as_str().to_string()).or_insert(n).to_string()
        };
        ts.iter()
            .map(|t| {
                let s = match &t.subject {
                    oxrdf::NamedOrBlankNode::BlankNode(b) => format!("_:{}", name(b)),
                    s => s.to_string(),
                };
                let o = match &t.object {
                    oxrdf::Term::BlankNode(b) => format!("_:{}", name(b)),
                    o => o.to_string(),
                };
                format!("{s} {} {o}", t.predicate)
            })
            .collect()
    }

    fn document(n: usize) -> String {
        let mut d = String::from(
            r#"<?xml version="1.0"?>
<!DOCTYPE rdf:RDF [ <!ENTITY obo "http://purl.obolibrary.org/obo/" > ]>
<rdf:RDF xmlns="http://ex.org/#" xml:base="http://ex.org/base" xml:lang="en"
     xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
     xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#"
     xmlns:owl="http://www.w3.org/2002/07/owl#">
  <owl:Ontology rdf:about=""/>
"#,
        );
        for i in 0..n {
            d.push_str(&format!(
                r##"  <owl:Class rdf:about="&obo;C{i}">
    <rdfs:label>class {i}</rdfs:label>
    <rdfs:subClassOf>
      <owl:Restriction>
        <owl:onProperty rdf:resource="#p"/>
        <owl:someValuesFrom rdf:nodeID="n{}"/>
      </owl:Restriction>
    </rdfs:subClassOf>
    <rdfs:comment rdf:parseType="Literal"><b>bold {i}</b></rdfs:comment>
  </owl:Class>
  <rdf:Description rdf:nodeID="n{i}"><rdf:type rdf:resource="http://www.w3.org/2002/07/owl#Class"/></rdf:Description>
  <!-- {i} -->
"##,
                (i + 7) % n.max(1)
            ));
        }
        d.push_str("</rdf:RDF>\n");
        d
    }

    /// the canonical triples and the prefixes of a parse
    type Parsed = (Vec<String>, Vec<(String, String)>);

    fn parse(doc: &str, threads: usize) -> crate::Result<Parsed> {
        let src = super::super::Source::from_bytes(
            doc.as_bytes().to_vec(),
            oxrdfio::RdfFormat::RdfXml,
            None,
        );
        let (t, p) = super::super::parse_triples(&src, threads)?;
        Ok((canonical(&t), p.into_iter().collect()))
    }

    #[test]
    fn a_cut_document_parses_to_the_whole_documents_triples() {
        for n in [3, 40, 300] {
            let d = document(n);
            let want = parse(&d, 1).unwrap();
            assert!(want.0.len() >= 7 * n);
            if n >= 40 {
                assert!(split(d.as_bytes(), 4).is_some());
            }
            for threads in [2, 4, 8] {
                assert_eq!(parse(&d, threads).unwrap(), want, "{n} {threads}");
            }
        }
    }

    #[test]
    fn a_repeated_id_in_two_pieces_fails_as_in_the_whole_document() {
        let d = document(300);
        for spacing in ["", "\t", "\n ", "\r\n"] {
            let b = d
                .replacen(
                    "<owl:Class rdf:about=\"&obo;C10\">",
                    &format!("<owl:Class rdf:ID{spacing}=\"same\">"),
                    1,
                )
                .replacen(
                    "<owl:Class rdf:about=\"&obo;C250\">",
                    &format!("<owl:Class rdf:ID{spacing}=\"same\">"),
                    1,
                );
            let want = parse(&b, 1).unwrap_err().to_string();
            assert_eq!(parse(&b, 8).unwrap_err().to_string(), want, "{spacing:?}");
        }
    }

    #[test]
    fn an_id_on_the_root_is_recognized() {
        for id in [&b"rdf:ID"[..], b"ID", b"i:D", b"i:", b"i:#ID", b"i:&#73;D"] {
            assert!(is_id(id));
        }
        for other in [&b"xmlns:ID"[..], b"xmlns", b"xml:base", b"r:bagID", b"r:id"] {
            assert!(!is_id(other));
        }
    }

    /// A scanner that gets the document a few bytes at a time finds the children of one
    /// that has it all.
    #[test]
    fn the_children_do_not_depend_on_how_the_document_arrives() {
        let odd = DOC.replace(
            "<?pi data > ?>",
            "<?pi data > ?><e a='/>' b=\"</rdf:RDF>\" /><f><!----><![CDATA[]]]]></f\n>",
        );
        for doc in [DOC.as_bytes(), odd.as_bytes()] {
            let start = head(doc).unwrap();
            let children = |step: usize| {
                let (mut i, mut depth, mut have) = (start, 0, start);
                let mut ends = Vec::new();
                loop {
                    let mut s = Scanner::new(&doc[..have], i, depth);
                    let child = s.child();
                    (i, depth) = (s.i, s.depth);
                    match child {
                        Child::Element => ends.push(i),
                        Child::End => return (ends, i),
                        Child::More => {
                            assert!(have < doc.len());
                            have = doc.len().min(have + step);
                        }
                        Child::Other => panic!("unexpected markup at {i}"),
                    }
                }
            };
            let want = children(doc.len());
            assert!(want.0.len() >= 4);
            assert!(doc[want.1..].starts_with(b"</rdf:RDF>"));
            for step in 1..40 {
                assert_eq!(children(step), want, "{step}");
            }
        }
    }

    /// The parser takes an attribute for `rdf:ID` by its namespace and local name joined
    /// and expanded, however the IRI is divided between the two.
    #[test]
    fn an_id_is_recognized_however_its_name_is_divided() {
        let ns = "http://www.w3.org/1999/02/22-rdf-syntax-ns";
        for (namespace, attribute) in [
            (format!("{ns}#"), "i:ID"),
            (format!("{ns}#I"), "i:D"),
            (format!("{ns}#ID"), "i:"),
            (ns.to_owned(), "i:#ID"),
            ("&rdfi;".to_owned(), "i:D"),
            (format!("{ns}#"), "i:&#73;D"),
            (format!("{ns}#&#7"), "i:3;D"),
        ] {
            let d = document(300)
                .replacen("[ ", &format!("[ <!ENTITY rdfi \"{ns}#I\" > "), 1)
                .replacen(
                    "xml:lang=",
                    &format!("xmlns:i=\"{namespace}\" xml:lang="),
                    1,
                );
            assert!(split(d.as_bytes(), 8).is_some());
            let id = |d: &str, class: &str, id: &str| {
                let about = format!("<owl:Class rdf:about=\"&obo;{class}\">");
                assert!(d.contains(&about));
                d.replacen(&about, &format!("<owl:Class {attribute}=\"{id}\">"), 1)
            };
            let one = id(&d, "C10", "same");
            let twice = id(&one, "C250", "same");
            let want = parse(&twice, 1).unwrap_err().to_string();
            assert!(want.contains("already been used"), "{attribute}: {want}");
            assert_eq!(parse(&twice, 8).unwrap_err().to_string(), want);
            let other = id(&one, "C250", "other");
            assert_eq!(parse(&other, 8).unwrap(), parse(&other, 1).unwrap());
        }
    }

    #[test]
    fn a_cut_document_fails_with_the_whole_documents_error() {
        let d = document(300);
        let broken = [
            d.replacen("</rdfs:label>", "</rdfs:labell>", 1),
            d.replacen(
                "rdf:resource=\"#p\"",
                "rdf:resource=\"#p\" rdf:resource=\"#q\"",
                1,
            ),
            d.replacen("&obo;C150", "&nope;C150", 1),
            d.replacen(
                "<rdf:Description rdf:nodeID=\"n200\">",
                "<rdf:Description rdf:nodeID=\"n200\" rdf:about=\"x\">",
                1,
            ),
        ];
        for b in &broken {
            assert_ne!(b, &d);
            let want = parse(b, 1).unwrap_err().to_string();
            assert_eq!(parse(b, 8).unwrap_err().to_string(), want);
        }
    }
}
