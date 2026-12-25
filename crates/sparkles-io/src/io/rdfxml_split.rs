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
//! written, so references between pieces hold. Two things span the document: the check that an `rdf:ID` is used
//! once, so a document with an attribute that may be `rdf:ID` is not cut, and the order of the triples,
//! which the caller keeps by joining the pieces in order.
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

    /// The parser of the `i`th piece, which `reader` reads.
    pub(super) fn parser<R: Read>(&self, i: usize, reader: R) -> oxrdfxml::ReaderRdfXmlParser<R> {
        self.fragments.for_reader(i, reader)
    }

    /// Whether the pieces together have used up the budget for expanding entities, so that
    /// the document is refused.
    pub(super) fn is_over_budget(&self) -> bool {
        self.fragments.is_over_budget()
    }

    /// The error of the budget if the pieces up to the `i`th have used it up.
    pub(super) fn check_budget(&self, i: usize) -> Result<(), oxrdfxml::RdfXmlSyntaxError> {
        self.fragments.check_budget(i)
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
const MAX_HEAD: usize = 256 << 10;

const RDF_NS: &[u8] = b"http://www.w3.org/1999/02/22-rdf-syntax-ns#";

impl Split {
    /// The `i`th piece: the head, a run and an end tag, with the document's own end on
    /// the last one.
    fn piece<'a>(&self, doc: &'a [u8], i: usize) -> impl Read + use<'a> {
        let (start, end) = self.runs[i];
        let tail: &'a [u8] = if i + 1 == self.runs.len() {
            &doc[self.end..]
        } else {
            b"</rdf:RDF>"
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
    let mut s = Scanner { b: doc, i: 0 };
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
    if attrs.iter().any(|(k, _)| is_id(k)) {
        return None;
    }
    let head = s.i;
    if head > MAX_HEAD {
        return None;
    }
    // runs of about equal size, cut after whole elements
    let size = (doc.len() - head).div_ceil(n);
    let mut runs = Vec::with_capacity(n);
    let mut start = head;
    // whether an element ends after `start`
    let mut open = false;
    let end = loop {
        s.space();
        match s.peek_markup()? {
            Markup::Comment => s.comment()?,
            Markup::Pi => s.pi()?,
            Markup::End => {
                let at = s.i;
                if s.end_tag()? != b"rdf:RDF" {
                    return None;
                }
                break at;
            }
            Markup::Start => {
                s.element()?;
                open = true;
                if s.i - start >= size {
                    runs.push((start, s.i));
                    start = s.i;
                    open = false;
                }
            }
            Markup::Cdata | Markup::Doctype | Markup::Text => return None,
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

struct Scanner<'a> {
    b: &'a [u8],
    i: usize,
}

type Attrs<'a> = Vec<(&'a [u8], &'a [u8])>;

impl<'a> Scanner<'a> {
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

    fn peek_markup(&self) -> Option<Markup> {
        let r = self.rest();
        if r.first() != Some(&b'<') {
            return Some(Markup::Text);
        }
        Some(if r.starts_with(b"<!--") {
            Markup::Comment
        } else if r.starts_with(b"<![CDATA[") {
            Markup::Cdata
        } else if r.starts_with(b"<!") {
            Markup::Doctype
        } else if r.starts_with(b"<?") {
            Markup::Pi
        } else if r.starts_with(b"</") {
            Markup::End
        } else {
            Markup::Start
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
    /// (`/>`), or `None` when it may have an `rdf:ID` attribute or is not
    /// closed.
    fn tag(&mut self) -> Option<bool> {
        let start = self.i;
        loop {
            let at = memchr::memchr3(b'>', b'"', b'\'', self.rest())?;
            let c = self.b[self.i + at];
            self.i += at + 1;
            if c == b'>' {
                break;
            }
            let close = memchr::memchr(c, self.rest())?;
            self.i += close + 1;
        }
        let tag = &self.b[start..self.i];
        if has_id(tag) {
            return None;
        }
        Some(tag.ends_with(b"/>"))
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

    /// One element and everything in it, from its start tag, by the depth of the tags.
    fn element(&mut self) -> Option<()> {
        let mut depth = 0usize;
        loop {
            match self.peek_markup()? {
                Markup::Comment => self.comment()?,
                Markup::Pi => self.pi()?,
                Markup::Cdata => self.cdata()?,
                Markup::End => {
                    self.past(b">")?;
                    depth = depth.checked_sub(1)?;
                }
                Markup::Start => {
                    if !self.tag()? {
                        depth += 1;
                    }
                }
                Markup::Doctype | Markup::Text => return None,
            }
            if depth == 0 {
                return Some(());
            }
            // text up to the next markup
            self.i += memchr::memchr(b'<', self.rest())?;
        }
    }
}

/// Whether a start tag has an attribute that [`is_id`]: a name before an `=` outside the
/// quoted values, with any white space between the two.
fn has_id(tag: &[u8]) -> bool {
    let space = |c: &u8| matches!(c, b' ' | b'\t' | b'\r' | b'\n');
    let mut quote = None;
    // the end of the last quoted value, which a name may follow at once
    let mut from = 0;
    for (i, &c) in tag.iter().enumerate() {
        match quote {
            Some(q) if c == q => {
                quote = None;
                from = i + 1;
            }
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'=' => {
                let before = &tag[from..i];
                let end = before.iter().rposition(|c| !space(c)).map_or(0, |j| j + 1);
                let name = &before[..end];
                let start = name.iter().rposition(space).map_or(0, |j| j + 1);
                if is_id(&name[start..]) {
                    return true;
                }
            }
            None => {}
        }
    }
    false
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
            DOC.replace("rdf:about=\"B\"", "rdf:ID=\"B\""),
            DOC.replace("rdf:about=\"B\"", "rdf:ID\t=\"B\""),
            DOC.replace("rdf:about=\"B\"", "r:ID\n =\r\"B\""),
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
        // the parser checks `rdf:bagID` on its own element only
        let bag = DOC.replace("rdf:about=\"B\"", "rdf:bagID=\"B\"");
        assert!(split(bag.as_bytes(), 3).is_some());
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
        assert!(!has_id(b"<x a=\"rdf:ID=\" b='ID = 1'>"));
        assert!(has_id(b"<x a=\"1\" r:ID =\"2\">"));
        assert!(has_id(b"<x a=\"1\"r:ID=\"2\">"));
        for ignored in [
            &b"<x xmlns:ID='1'>"[..],
            b"<x xmlns='1'>",
            b"<x r:bagID='1'>",
            b"<x r:id='1'>",
        ] {
            assert!(!has_id(ignored));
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
