# oxrdfxml 0.2.6, patched

This is [oxrdfxml](https://crates.io/crates/oxrdfxml) 0.2.6 from the Oxigraph project
(<https://github.com/oxigraph/oxigraph>, `lib/oxrdfxml`), copyright the Oxigraph
developers, dual-licensed under MIT or Apache-2.0 (as stated in its `Cargo.toml`). It is
used through `[patch.crates-io]` in the workspace `Cargo.toml` and in the manifests of
the Python, JVM and Node bindings, so every RDF/XML reader in Sparkles, including those
that `oxrdfio` builds, is this copy.

The changes are Sparkles patches in `src/parser.rs`, marked `Sparkles patch`, and the new
modules `src/canonical.rs`, `src/entities.rs` and `src/ids.rs`.

- **Exclusive canonical `rdf:parseType="Literal"` content.** RDF/XML Syntax 2004 §7.2.17
  makes the literal of `parseTypeLiteralPropertyElt` the exclusive canonicalization,
  with comments and an empty InclusiveNamespaces PrefixList, of the element's content,
  and RDF Concepts 2004 §5.1 admits only that spelling in the lexical space of
  `rdf:XMLLiteral`. 0.2.6 reserializes the content with every namespace declaration in
  scope on each top-level element and the source's attribute order, drops comments and
  processing instructions, and decodes character references before it writes the text
  again, so `&#xD;` became a literal carriage return. The parser now also writes the
  canonical form from the events it reads (`canonical.rs`). Text, CDATA sections,
  comments and processing instructions are kept as Canonical XML 1.0 writes them, with
  literal line breaks normalized and a referenced carriage return written as `&#xD;`. A
  start tag declares only the prefixes it visibly uses, where the nearest ancestor that
  uses them does not bind them to the same value, and its attributes follow in namespace
  URI and local name order. The canonicalizer was written from the recommendations, and
  no canonicalization library source was read or copied.

- **The upstream spelling where canonicalization fails.** Canonical XML 1.0 §2.1 fails
  on a relative namespace URI, and content that is not namespace-well-formed has no
  canonical form. The form is also not kept past four times the bytes of its source, or
  of the upstream spelling when that is longer, plus 1,024 bytes, since a declaration
  made once on an ancestor is written again on each descendant that uses it. In those
  cases the literal is the upstream spelling, which is outside the lexical space. The
  parser keeps both spellings while it reads a literal and drops one at its end, which
  can double the memory that the content of one literal takes while it is read.

- **One declaration per prefix in the upstream spelling.** 0.2.6 writes each prefix in
  scope on a top-level element of the content, including those the element declares
  itself, which it has already copied from its attributes, so `<p:a xmlns:p="urn:p"/>`
  carries `xmlns:p` twice. The prefixes the element declares are written once.

- **A budget for entity expansion.** 0.2.6 limits how deeply the entities that a document
  type declares nest but not how much they expand, so a document of a few hundred bytes
  can still ask for gigabytes.
  A document may now declare 1,024 entities, each of which expands to at most 16 KiB and
  refers to others at most 8 levels deep. The declared values and the expansions in the
  document take at most 1 MiB together, where the expansion of an attribute value, a text
  or a name counts only past 256 bytes and four times its written length. Entities that
  stand for namespaces are therefore not limited in how often they are used. Each
  expansion is measured before it is made (`entities.rs`), and a document past a limit is
  a syntax error. The limits are public constants of the crate.

- **Fragments of one document.** `RdfXmlParser::for_fragments` reads the prolog and the
  root start tag of a document once and gives parsers for pieces of it that run on
  several threads. They share the declared entities and one expansion budget, so cutting
  a document does not multiply its limits. A value is counted before
  it is expanded. `RdfXmlFragments::restart` gives back what later fragments counted, so
  the first error of a document over the budget can be found in order.
  `RdfXmlParser::for_streamed_fragments` does the same without the number of fragments, so
  a document can be cut as it is read. A fragment skips the document type declaration of
  the prolog, which was read before. A declaration after the root start tag is read by the
  fragment that has it, as 0.2.6 does in a whole document. Its entities hold in that
  fragment only, so a caller keeps what follows such a declaration in the same fragment.

- **One `rdf:ID` check for all fragments.** 0.2.6 keeps the `rdf:ID` values of one parser.
  The parsers of the fragments share them (`ids.rs`), each with the place of its first use
  in the document. `RdfXmlFragments::repeated_id` gives the first use that repeats an
  earlier one, even when the later of the two is read first. When the text before a start
  tag has an error, the parser of a fragment returns it without reading the start tag,
  whose `rdf:ID` would otherwise count for the other fragments. The error does not end the
  iterator. As in 0.2.6, a caller that asks for more gets what follows the error, and the
  `rdf:ID` values there count for the other fragments too. A caller that needs the first
  error of the document therefore drops the parser of a fragment at its first error. The
  values of the whole document are kept in memory, as in
  0.2.6, with 16 bytes more for each.

- **Text and references as one run.** `quick-xml` 0.42 gives each reference in text as an
  event of its own. 0.2.6 expands them one by one. The parser here puts a run of text and
  references together again as it was written and expands it once when another event ends
  it, so the entity budget and the canonical form see whole values. Text that follows a
  comment, a processing instruction or a CDATA section belongs to the same literal.
  Where no literal can stand, white space is dropped when its run ends and other text is
  refused there, so white space around many comments does not build up in memory.

- **Attribute values expand once.** 0.2.6 reads attribute values through
  `normalized_value_with`, which expands references that it finds in the value of an
  entity again. The entity `<!ENTITY a "&#38;e;">` stands for the text `&e;`, and that
  second expansion would not be counted against the budget. The parser here normalizes
  white space as XML 1.0 §3.3.3 asks and expands declared entities once, with their values
  taken from the declarations it has already measured.

- **Namespaces that are written with entities.** 0.2.6 refuses `rdf:parseType="Literal"`
  content when a namespace in scope is not an absolute IRI as it is written, which refuses
  every ontology that declares `xmlns:owl="&owl;"` on its root. That check is left out.

- **More namespace declarations.** `quick-xml` 0.42 refuses a document with more than 128
  namespace declarations in scope. The parser here accepts 1,024
  (`MAX_NAMESPACE_BINDINGS`), since ontologies that import many vocabularies declare more
  than 128, and the bound still limits the memory and time that a start tag can take.

An `rdf:datatype` literal keeps the lexical form of its text, as §7.2.16 says, whatever
its datatype, so `rdf:datatype="&rdf;XMLLiteral"` content is the same term as the same
spelling in Turtle or N-Triples.

Like the published crate, the copy has no `LICENSE` files. The license is the
`Cargo.toml` field. The copy will be dropped once an oxrdfxml release canonicalizes
`rdf:parseType="Literal"` content and bounds entity expansion.

## Review of the patches

The copy was compared with the `oxrdfxml-0.2.6.crate` archive from crates.io on 2026-12-26.
The archive's SHA-256 digest is
`93567f2369bcdead8aed39e0607546d5a113bc88d0203cf9f8446bf0fddd2b20`.

- The differences are in `src/lib.rs`, which declares the new modules and exports the limits
  and `RdfXmlFragments`, and in `src/parser.rs`. `src/canonical.rs`, `src/entities.rs` and
  `src/ids.rs` are new. `Cargo.toml` is unchanged, so the patches add no dependency, feature or build script.
  The archive's `Cargo.lock`, `Cargo.toml.orig` and `.cargo_vcs_info.json` are left out.
- Each difference has an entry in this file.
- The patches contain no `unsafe` code and no file, network, process or environment access.
- Text, attribute values and names are charged to the entity budget before they are
  expanded, and the canonical form is dropped when it passes its size limit.
- The RustSec database has no advisory for `oxrdfxml`. The advisories for `quick-xml`
  (RUSTSEC-2026-0194 and RUSTSEC-2026-0195) are fixed in 0.41, and this release requires 0.42.
- The port from 0.2.5 was compared with that copy on 300,000 generated documents. Each
  document that the old copy read is read by the new one. The results differ where XML asks
  for it: a line break or tab written in an attribute value is a space, `\r\n` and `\r` in
  text are `\n`, and text after a comment, a processing instruction or a CDATA section is
  read. The old copy refused most of the documents with such text and dropped white space
  there.
