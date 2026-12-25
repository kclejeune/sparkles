---
description: RDF 1.2 and SPARQL serialization formats, CLI database and file tools, formatter, linter, LSP editor support, and query frontends.
---

# Formats, CLI tools, and editor support

Teams sharing RDF and SPARQL across servers, scripts, and editors need consistent parsing,
formatting, and diagnostics. Sparkles shares one format stack, formatter, and linter across
the server, CLI, browser workbench, and bindings. CLI and LSP checks for SPARQL are
complete, while embedded queries have narrower editor support. The linter refuses inputs
above `--max-bytes` and skips embedded SHACL in N-Triples, N-Quads, or ambiguous blank
nodes. It also skips JSON-LD `@index` queries, files over 8 MiB, and expansions above 4×
([limits](../guides-limitations.md#querying)).

## RDF 1.2 and result formats

Sparkles reads and writes RDF 1.2 object triple terms, reification, and directional
literals across graph, result, and tabular formats ([API.md](../API.md),
[USAGE.md](../USAGE.md), [conformance](README.md#standards-conformance)).

- **Graph and quad syntaxes:** Turtle, TriG, N-Triples, N-Quads, JSON-LD, RDF/XML, TriX, RDF Thrift, RDF Protobuf, RDF/JSON, and OWL 2 Functional-Style Syntax (`.ofn`).
- **SPARQL result formats:** JSON, XML, CSV, TSV, SPARQL Results Thrift, and native `application/x-sparkles+json` (graph answers use one array; default-graph quads use `null`).
- **Tabular and declarative imports:** [CSV and TSV](../specs/C05-tabular-imports.md) (default rules, CSVW, Tarql) and [R2RML, RML, and YARRRML](../specs/F19-mappings-and-virtual-graphs/README.md) via `sparkles map`.

## JSON-LD forms

Plain JSON-LD output streams in the order of the answer. The `sparkles_io::jsonld`
module, which the `sparkles` crate exports as `sparkles::jsonld`, also implements the
[JSON-LD 1.1 processing algorithms](https://www.w3.org/TR/json-ld11-api/) and
[framing](https://www.w3.org/TR/json-ld11-framing/) on Sparkles' own RDF terms. Each form
is available over HTTP and in the `convert`, `dump` and `query` commands.

| Form | Result | HTTP | CLI |
|---|---|---|---|
| Expanded | Every IRI is written in full and no context is needed to read the document. | `jsonld=expand` | `--jsonld-mode expand` |
| Compacted | A context shortens IRIs and values. Without one, the prefixes of the data are declared. | `jsonld=compact` | `--jsonld-mode compact` |
| Flattened | Each node appears once with all of its properties, and a context may compact the result. | `jsonld=flatten` | `--jsonld-mode flatten` |
| Framed | A frame selects nodes and arranges them in the tree it describes. | `jsonld=frame` | `--jsonld-mode frame` |

[API.md](../API.md#json-ld-forms) describes the media type profiles and parameters, and
[USAGE.md](../USAGE.md#json-ld-forms) describes the command options.

### Remote contexts and limits

A document, context or frame can name a remote context by IRI. Sparkles does not fetch it.
The CLI and the server read the contexts registered with `--jsonld-context IRI=FILE`, and
any other IRI is an error. An application that embeds the library chooses a loader.
`OfflineLoader` refuses every IRI and is the default, and `MapLoader` serves registered
documents. `PolicyLoader` calls a fetch function that the application supplies, and only for
the origins that its `RemotePolicy` permits. The fetch function itself must check redirects
and resolved addresses, for which the policy provides `permits` and `is_public_address`.

Each operation is bounded by nesting depth (512), distinct remote contexts (32), processing
steps (2^30) and estimated working memory (4 GiB). The contexts count in total, however they
refer to one another, and the working memory includes intermediate documents. An application
can lower these limits, supply a cancellation check, or charge the memory to a budget of its
own. JSON text read by Sparkles is also limited to 128 levels of nesting. Building a form
holds the whole document in memory, while plain JSON-LD output streams. This trades memory for a shape that depends on every node of the answer.

### Unsupported JSON-LD features

RDF 1.2 triple terms have no JSON-LD 1.1 representation, so a form that meets one is
refused. A term of type `@json` holds one literal, so further JSON literals of the property
are written in full under its IRI, and compaction fails when the term is that IRI. The
JSON-LD 1.0 processing mode and the extraction of JSON-LD from HTML scripts are
unsupported. The language bindings and the MCP tools do not expose the forms. Item 1782 in
the [roadmap](../ROADMAP-DETAILS.md) tracks these gaps.

## Command line

The `sparkles` binary combines the server,
[TDB2-style database commands](../specs/G05-command-line-tools.md), and
[Jena-compatible file tools](../USAGE.md#file-tools).

| Group | Main commands | Notes |
|---|---|---|
| Data and queries | `load`, `query`, `update`, `patch`, `dump` | Target local `--loc` or remote `--server` with `--dataset`. |
| Maintenance and history | `compact`, `clone`, `stats`, `log`, `check`, `diff`, `snapshot`, `backup`, `repo` | `compaction`, `quota`, and `describe-settings` also run remotely. |
| Reasoning and schemas | `infer`, `shacl`, `shex`, `validation`, `schema`, `queries`, `graphql`, `index` | `index vector` supports remote targets. |
| File and protocol tools | `convert` (`riot`), `qparse`, `uparse`, `compare` (`rdfdiff`), `rsparql`, `rupdate`, `rset`, `rdfpatch` | `iri` and `langtag` validate identifiers; `completions` and `man` generate shell docs. |

Remote commands read `SPARKLES_SERVER` and saved logins. For target selection,
`sparkles update` lets `--loc` override the environment variable, rejects mixing local and
remote flags (exit status 2), checks branch agreement on qualified names like `ds@review`,
and previews local writes with dry-run mode ([USAGE.md](../USAGE.md#previewing-a-write)).

```sh
sparkles query --loc ./data/org 'SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }'
sparkles update --loc ./data/org --dry-run 'DELETE WHERE { ?s <urn:deprecated> true }'
sparkles qparse --print plan 'SELECT ?s WHERE { ?s a <urn:Person> }'
```

## Formatter and editor support

One formatter, linter, and language server run across the CLI, HTTP endpoints, web UI, and
editors:

- **Formatting (`sparkles-fmt`):** formats SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACLC via `sparkles fmt` and the HTTP format endpoint, preserving comments and verifying parse equivalence ([USAGE.md](../USAGE.md#formatting), [API.md](../API.md#formatting)). Configured via `.sparklesfmt.toml`, with streaming for large inputs and RDFC-1.0 `--canonicalize`.
- **Linting (`sparkles lint`):** runs 19 rules across SPARQL, RDF, JSON-LD, and SHACLC via CLI, `POST /$/lint`, MCP, and web editors with `--fix` for safe edits ([spec](../specs/X04-linter.md), [USAGE.md](../USAGE.md#linting)).
- **Editor and UI support:** `sparkles lsp` speaks stdio LSP with formatting, diagnostics, completion, and quick fixes ([editors.md](../editors.md)). The UI embeds `sparkles-fmt-wasm` with a server fallback ([ui/README.md](../../ui/README.md#formatting-in-the-browser)).

## Query frontends beyond SPARQL

- **GraphQL:** installing a mapping schema with `sparkles graphql` enables the [GraphQL endpoint](../server/README.md#graphql).
- **Datalog:** `.decl` relations, stratified `not`, and `head :- body.` clauses run across materialization, demand derivation, and explanations ([reasoning](../reasoning/README.md#query-time-reasoning-and-datalog-rules)).
