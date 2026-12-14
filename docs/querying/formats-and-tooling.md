---
description: RDF 1.2 and SPARQL serialization formats, CLI database and file tools, SPARQL and RDF formatter, linter, LSP editor support, and query frontends.
---

# Formats, CLI tools, and editor support

Sparkles reads and writes W3C and Jena RDF/[SPARQL](README.md) formats across the server, CLI, and bindings, sharing one formatter and linter everywhere.

## RDF 1.2 and result formats

Sparkles supports RDF 1.2 object triple terms, reification, and directional literals across graph, result, and tabular formats ([API.md](../API.md), [USAGE.md](../USAGE.md), [SPARQL conformance](README.md#standards-conformance)).

- Graph and quad syntaxes cover Turtle, TriG, N-Triples, N-Quads, JSON-LD, RDF/XML, TriX, RDF Thrift, RDF Protobuf, RDF/JSON, and OWL 2 Functional-Style Syntax (`.ofn`).
- SPARQL result formats cover JSON, XML, CSV, TSV, SPARQL Results Thrift, and `application/x-sparkles+json` with executed plans.
- Tabular and declarative imports cover [CSV and TSV](../specs/C05-tabular-imports.md) via default rules, CSVW, or Tarql (`sparkles load`, `sparkles csv`), and [R2RML, RML, and YARRRML](../specs/F19-mappings-and-virtual-graphs/README.md) via `sparkles map`.

## Command line

The `sparkles` binary bundles the server, [TDB2-style database commands](../specs/G05-command-line-tools.md), and [Jena-compatible file tools](../USAGE.md#file-tools).

- Database commands cover `load`, `query`, `update`, `patch`, `dump`, `compact`, `compaction`, `clone`, `stats`, `log`, `check`, `diff`, `snapshot`, `backup`, `repo`, `infer`, `shacl`, `shex`, `validation`, `schema`, `queries`, `graphql`, `text-index`, `vector`, `geo-index`, `quota`, `describe-settings`, and `vocab-index`.
- Remote-capable commands (`load`, `query`, `update`, `patch`, `vector`, `compaction`, `quota`, and `describe-settings`) target servers via `--server` and `--dataset`, or via `SPARKLES_SERVER` with saved logins.
- File and protocol tools provide `convert` (`riot`), `qparse` and `uparse` (SSE and physical plans), `compare` (`rdfdiff`, RDFC-1.0), `rsparql`, `rupdate`, `rset`, and `rdfpatch`.
- Validation and documentation tools include `iri` and `langtag` (also available in `convert --check`, `load --check`, and `/$/validate/iri`, with `--strict` promoting warnings), plus `sparkles completions` (bash, zsh, fish, elvish, PowerShell) and `sparkles man` ([USAGE.md](../USAGE.md#shell-completions-and-man-pages)).

For target selection, `sparkles update` lets `--loc DIR` override `SPARKLES_SERVER`, rejects mixing `--loc` with explicit remote flags (exit status `2`), checks that a qualified dataset name such as `ds@review` matches any non-main `--branch`, and previews local changes with `--dry-run` ([USAGE.md](../USAGE.md#previewing-a-write)).

```sh
sparkles query --loc ./data/org 'SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }'
sparkles update --loc ./data/org --dry-run 'DELETE WHERE { ?s <urn:deprecated> true }'
sparkles qparse --print plan 'SELECT ?s WHERE { ?s a <urn:Person> }'
```

## Formatter and editor support

Sparkles shares one formatter, linter, and language server across the CLI, HTTP endpoints, web UI, and external editors.

- `sparkles-fmt` formats SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACLC via `sparkles fmt` and `POST /$/format` under the default `fmt` feature ([USAGE.md](../USAGE.md#formatting), [API.md](../API.md#formatting)). It preserves comments and verifies parse equivalence and idempotence. `.sparklesfmt.toml` configures width, indentation, prefix grouping and pruning, `a` shorthand, IRI compaction, quotes, aligned `VALUES`, and `turtle-layout = "conventional"` beside the diff-friendly default. Inputs past `--max-bytes` stream statement by statement unless sorting, and N-Triples and N-Quads support parallel canonical formatting, `--sort`, and RDFC-1.0 `--canonicalize`.
- `sparkles lint` runs 19 rules across SPARQL, RDF, JSON-LD, and SHACLC via the CLI, `POST /$/lint`, MCP `lint`, and web editors ([spec](../specs/X04-linter.md), [USAGE.md](../USAGE.md#linting)). Rules check prefixes, variables, cartesian products, `SELECT *` with grouping, `FILTER` scope, IRIs, language tags, datatypes, deprecated names, unmapped JSON-LD terms, and embedded SHACL SPARQL (`sh:select`, `ask`, `construct`, `update` with `sh:declare`), configurable via `.sparklesfmt.toml` or `--rule` with `--fix` for safe edits.
- `sparkles lsp` speaks stdio LSP with formatting, diagnostics, prefix completion, and quick fixes ([editors.md](../editors.md) for Neovim, Helix, Emacs, and VS Code). The UI embeds `sparkles-fmt-wasm` with a `POST /$/format` fallback ([ui/README.md](../../ui/README.md#formatting-in-the-browser)) and syncs the visual Pattern pane ([Explore and query](../visualization/explore-and-query.md#query-page)).

## Query frontends beyond SPARQL

Sparkles exposes read-only GraphQL and Datalog rule evaluation alongside SPARQL.

- Installing a mapping schema with `sparkles graphql` enables the read-only [GraphQL endpoint](../server/README.md#graphql).
- Datalog `.decl` relations, stratified `not`, and `head :- body.` clauses run across materialization, demand derivation, and explanations ([Reasoning](../reasoning/README.md#query-time-reasoning-and-datalog-rules)).

## Known gaps

- The linter reads whole files, refuses inputs above `--max-bytes`, skips embedded SHACL in N-Triples, N-Quads, or ambiguous blank nodes, and skips JSON-LD `@index` queries, files over 8 MiB, or expansions above 4×.
- Mappings run as imports only rather than virtual SQL, PostgreSQL, DuckDB, or Parquet queries, expose 20 SPARQL function maps, and run stored mappings synchronously without a UI page. CSVW checks are strict, template lookups mint fresh blank nodes, and fractional or exponent JSON numbers lose original spelling.
- Sparkles omits openCypher, [JSON query languages](../specs/C24-json-query-languages.md), and standalone Datalog `?-` queries, and the CLI manages stored queries locally only.
