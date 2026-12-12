---
description: RDF 1.2 and SPARQL serialization formats, CLI database and file tools, SPARQL and RDF formatter, linter, LSP editor support, and query frontends.
---

# Formats, CLI tools, and editor support

The server, CLI and bindings read and write RDF and [SPARQL](README.md)
results in W3C and Apache Jena formats. The CLI, HTTP API, language server
and web UI share the same formatter and linter.

## RDF 1.2 and result formats

Sparkles supports RDF 1.2 triple terms in object position, reification and directional literals. Check the format and binding before exchanging these terms. The [SPARQL suite](README.md#standards-conformance) tests the query language separately.

| Category | Supported formats |
|---|---|
| RDF graph and quad syntaxes | Turtle, TriG, N-Triples, N-Quads, JSON-LD, RDF/XML, TriX, RDF Thrift, RDF Protobuf, RDF/JSON, and OWL 2 Functional-Style Syntax (`.ofn`). |
| SPARQL result syntaxes | SPARQL Results JSON, XML, CSV, TSV, SPARQL Results Thrift, and `application/x-sparkles+json` (including the executed plan). |
| Tabular and declarative imports | [CSV and TSV imports](../specs/C05-tabular-imports.md) use default rules, CSVW or Tarql templates through `sparkles load` and `sparkles csv`. Use `sparkles map` for [R2RML, RML and YARRRML](../specs/F19-mappings-and-virtual-graphs/README.md). |

Exact media types, content negotiation, and streaming parameters live in [API.md](../API.md) and [USAGE.md](../USAGE.md).

## Command line

The `sparkles` binary includes the server, [TDB2-style database commands](../specs/G05-command-line-tools.md)
and [Jena-compatible file and protocol tools](../USAGE.md#file-tools).

| Command group | Subcommands and behavior |
|---|---|
| Database operations | Runs local operations (`load`, `query`, `update`, `patch`, `dump`, `compact`, `compaction`, `clone`, `stats`, `log`, `check`, `diff`, `snapshot`, `backup`, `repo`, `infer`, `shacl`, `shex`, `validation`, `schema`, `queries`, `graphql`, `text-index`, `vector`, `geo-index`, `quota`, `describe-settings`, `vocab-index`). |
| Remote-capable commands | `load`, `query`, `update`, `patch`, `vector`, `compaction`, `quota`, and `describe-settings` also target a remote server via `--server` and `--dataset` (or `SPARKLES_SERVER` with saved logins). |
| File and protocol tools | Provides `convert` (`riot`) for streaming RDF validation and conversion, `qparse` and `uparse` for formatting and SSE/physical plans, `compare` (`rdfdiff`) for RDFC-1.0 isomorphism, `rsparql`, `rupdate`, `rset`, and `rdfpatch`. |
| IRI and language-tag checks | `iri` and `langtag` inspect components, normal forms, canonical case, and scheme warnings; the same checks run under `convert --check`, `load --check`, and `/$/validate/iri`, with `--strict` promoting warnings to errors. |
| Completions and man pages | Generates shell completions for bash, zsh, fish, elvish, and PowerShell via `sparkles completions` and manual pages via `sparkles man` ([USAGE.md](../USAGE.md#shell-completions-and-man-pages)). |

Target selection for `sparkles update` prefers `--loc DIR` over `SPARKLES_SERVER`, rejects mixing `--loc` with remote flags (exit status 2), and checks that a qualified dataset name such as `ds@review` agrees with any non-main `--branch`. Running `sparkles update --loc DIR --dry-run` previews changes against a local database without committing ([Previewing a write](../USAGE.md#previewing-a-write)).

```sh
sparkles query --loc ./data/org 'SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }'
sparkles update --loc ./data/org --dry-run 'DELETE WHERE { ?s <urn:deprecated> true }'
sparkles qparse --print plan 'SELECT ?s WHERE { ?s a <urn:Person> }'
```

## Formatter and editor support

The formatter, linter, and language server share one engine across the CLI, HTTP API, web UI, and external editors.

| Tool | Scope and entry points |
|---|---|
| Formatter (`sparkles-fmt`) | Formats SPARQL queries and updates, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACL Compact Syntax via `sparkles fmt` and `POST /$/format` (cargo feature `fmt`, on by default; [USAGE.md](../USAGE.md#formatting), [API.md](../API.md#formatting)). |
| Linter (`sparkles lint`) | Runs 19 rules across SPARQL, RDF, JSON-LD, and SHACLC via CLI, `POST /$/lint`, MCP `lint`, and the web UI editors ([lint rules](../specs/X04-linter.md), [USAGE.md](../USAGE.md#linting)). |
| Language server and WASM | `sparkles lsp` speaks LSP over stdio with formatting, live syntax and lint diagnostics, prefix completion, and safe quick fixes ([editors.md](../editors.md)). The web UI embeds `sparkles-fmt-wasm` and falls back to `POST /$/format` when absent ([ui/README.md](../../ui/README.md#formatting-in-the-browser)). |

The formatter preserves comments and verifies that every formatted output parses to the identical algebra, dataset, or JSON and is idempotent. `.sparklesfmt.toml` configures line width, indentation, prefix grouping and pruning, `a` shorthand, IRI compaction, quote style, aligned `VALUES`, and `turtle-layout = "conventional"` beside the default diff-friendly layout. Large files above `--max-bytes` format statement by statement in bounded memory unless sorting is requested, and N-Triples and N-Quads also support parallel canonical formatting, external `--sort`, and RDFC-1.0 `--canonicalize`.

The linter checks for undefined or unused prefixes, unused or unbound variables, cartesian products, `SELECT *` with grouping, `FILTER` scope issues, malformed IRIs, language tags, suspicious datatypes, deprecated names, and unmapped JSON-LD terms. Inside Turtle, TriG, and JSON-LD shapes graphs, it validates embedded SPARQL in `sh:select`, `sh:ask`, `sh:construct`, and `sh:update` using `sh:declare` prefixes and pre-bound SHACL variables. Severities are configurable in `.sparklesfmt.toml` or via `--rule`, and `--fix` applies verified safe fixes. Editor guides in [editors.md](../editors.md) cover Neovim, Helix, Emacs, and VS Code.

In the web UI, the Pattern pane stays synchronized beside the formatted SPARQL text editor so graph patterns, optional blocks, and filters can be inspected and edited visually ([Explore and query guide](../visualization/explore-and-query.md#query-page)).

![The SPARQL query editor beside the Pattern pane showing variable nodes, triple edges, an optional dashed hull, a filter chip, a locked BIND block and result rows](../images/pattern.png)

## Query frontends beyond SPARQL

| Frontend | Status and guide |
|---|---|
| GraphQL | Install a mapping schema with `sparkles graphql`. The [GraphQL endpoint](../server/README.md#graphql) accepts read-only queries. |
| Datalog rules | Declared Datalog relations (`.decl`), stratified `not` negation, and `head :- body.` clauses run inside the reasoner across materialization, demand derivation, and explanations ([Reasoning guide](../reasoning/README.md#query-time-reasoning-and-datalog-rules)). |

## Known gaps

| Area | Current limitation |
|---|---|
| Linter input | `sparkles lint` reads whole files and refuses inputs above `--max-bytes`. It skips embedded SHACL queries in N-Triples and N-Quads and when the blank node containing the query is ambiguous. |
| JSON-LD linting | The linter skips embedded SHACL queries in `@index` maps, documents over 8 MiB and documents that expand to more than four times their input size. |
| Mapping sources | Mappings import data into the store. They cannot query virtual graphs in place or read PostgreSQL, DuckDB or Parquet in object storage. |
| Mapping runs | Function maps support 20 SPARQL functions. Stored mappings run synchronously and have no page in the web UI. |
| Tabular and JSON values | CLI and upload imports use strict CSVW checks. Template lookups create fresh blank nodes. JSON numbers with fractions or exponents lose their original spelling. |
| Query languages and tools | Sparkles lacks openCypher, [JSON query languages](../specs/C24-json-query-languages.md) and standalone Datalog `?-` queries. The CLI manages stored queries only on local datasets. |
