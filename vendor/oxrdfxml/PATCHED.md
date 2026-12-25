# oxrdfxml 0.2.5, patched

This is [oxrdfxml](https://crates.io/crates/oxrdfxml) 0.2.5 from the Oxigraph project
(<https://github.com/oxigraph/oxigraph>, `lib/oxrdfxml`), copyright the Oxigraph
developers, dual-licensed under MIT or Apache-2.0 (as stated in its `Cargo.toml`). It is
used through `[patch.crates-io]` in the workspace `Cargo.toml` and in the manifests of
the Python, JVM and Node bindings, so every RDF/XML reader in Sparkles, including those
that `oxrdfio` builds, is this copy.

The changes are Sparkles patches in `src/parser.rs`, marked `Sparkles patch`, and the new
modules `src/canonical.rs` and `src/entities.rs`.

- **Exclusive canonical `rdf:parseType="Literal"` content.** RDF/XML Syntax 2004 §7.2.17
  makes the literal of `parseTypeLiteralPropertyElt` the exclusive canonicalization,
  with comments and an empty InclusiveNamespaces PrefixList, of the element's content,
  and RDF Concepts 2004 §5.1 admits only that spelling in the lexical space of
  `rdf:XMLLiteral`. 0.2.5 reserializes the content with every namespace declaration in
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

- **One declaration per prefix in the upstream spelling.** 0.2.5 wrote each prefix in
  scope on a top-level element of the content, including those the element declares
  itself, which it had already copied from its attributes, so `<p:a xmlns:p="urn:p"/>`
  carried `xmlns:p` twice. The prefixes the element declares are written once.

- **A budget for entity expansion.** 0.2.5 expands the entities that a document type
  declares without a limit, so a document of a few hundred bytes could ask for gigabytes.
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

An `rdf:datatype` literal keeps the lexical form of its text, as §7.2.16 says, whatever
its datatype, so `rdf:datatype="&rdf;XMLLiteral"` content is the same term as the same
spelling in Turtle or N-Triples.

Like the published crate, the copy has no `LICENSE` files. The license is the
`Cargo.toml` field. The copy will be dropped once an oxrdfxml release canonicalizes
`rdf:parseType="Literal"` content and bounds entity expansion.

## Review of the patches

The copy was compared with the `oxrdfxml-0.2.5.crate` archive from crates.io on 2026-12-25.
The archive's SHA-256 digest is
`b69a81d41e2ee7d0d296980e6e44d3d2282f558cd82a8b3b4988c2eb06a6e07d`.

- The differences are in `src/lib.rs`, which declares the new modules and exports the limits
  and `RdfXmlFragments`, and in `src/parser.rs`. `src/canonical.rs` and `src/entities.rs` are
  new. `Cargo.toml` is unchanged, so the patches add no dependency, feature or build script.
  The archive's `Cargo.lock`, `Cargo.toml.orig` and `.cargo_vcs_info.json` are left out.
- Each difference has an entry in this file.
- The patches contain no `unsafe` code and no file, network, process or environment access.
- Text, attribute values and names are charged to the entity budget before they are
  expanded, and the canonical form is dropped when it passes its size limit.
- The RustSec database has no advisory for `oxrdfxml`. It has two for `quick-xml` 0.37, which
  this release requires. RUSTSEC-2026-0194 is a duplicate check that takes quadratic time in
  the attributes of a start tag, and RUSTSEC-2026-0195 is unbounded memory for its namespace
  declarations. The parser uses both affected paths, and no patch here limits them.
- The later release 0.2.6 moves to `quick-xml` 0.42, which has both fixes. It limits how
  deeply entities nest but not how much they expand, and it does not canonicalize XML
  literals, so the patches are still needed on top of it. Item 1807 of the
  [roadmap](../../docs/ROADMAP-DETAILS.md) covers the port.
