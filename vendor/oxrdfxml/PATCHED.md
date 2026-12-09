# oxrdfxml 0.2.5, patched

This is [oxrdfxml](https://crates.io/crates/oxrdfxml) 0.2.5 from the Oxigraph project
(<https://github.com/oxigraph/oxigraph>, `lib/oxrdfxml`), copyright the Oxigraph
developers, dual-licensed under MIT or Apache-2.0 (as stated in its `Cargo.toml`). It is
used through `[patch.crates-io]` in the workspace `Cargo.toml` and in the manifests of
the Python, JVM and Node bindings, so every RDF/XML reader in Sparkles, including those
that `oxrdfio` builds, is this copy.

The changes are Sparkles patches in `src/parser.rs`, marked `Sparkles patch`, and the new
module `src/canonical.rs`.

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

An `rdf:datatype` literal keeps the lexical form of its text, as §7.2.16 says, whatever
its datatype, so `rdf:datatype="&rdf;XMLLiteral"` content is the same term as the same
spelling in Turtle or N-Triples.

Like the published crate, the copy has no `LICENSE` files. The license is the
`Cargo.toml` field. The copy will be dropped once an oxrdfxml release canonicalizes
`rdf:parseType="Literal"` content.
