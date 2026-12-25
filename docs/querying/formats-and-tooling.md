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

- **GraphQL:** installing a mapping schema with `sparkles graphql` enables the read-only [GraphQL endpoint](../server/README.md#graphql).
- **Datalog:** `.decl` relations, stratified `not`, and `head :- body.` clauses run across materialization, demand derivation, and explanations ([reasoning](../reasoning/README.md#query-time-reasoning-and-datalog-rules)).
