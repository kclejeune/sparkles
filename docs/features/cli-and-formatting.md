---
description: Single-binary CLI for local and remote datasets, RDF 1.2 file conversion and graph comparison, formatting, semantic linting, completions, and OpenAPI export.
---

# CLI, formatting, and linting

One `sparkles` binary runs the server, queries local or remote datasets, converts and diffs RDF files, formats graphs and queries, and checks projects in CI. The same formatter, linter, and query engine back local shells, editors, CI pipelines, and the browser UI.

## Local vs. remote datasets

Dataset subcommands target a local directory (`--store`), a stopped catalog, or a running HTTP server (`--server`). Local writes hold an exclusive `sparkles.lock`, so live datasets served by `sparkles serve` accept queries and updates over HTTP.

Load a local file, run a query, and preview an update without committing:

```sh
sparkles load --create --store ./db catalog.ttl
sparkles query --store ./db \
  'SELECT ?class (COUNT(*) AS ?n) WHERE { ?s a ?class } GROUP BY ?class ORDER BY DESC(?n)'
sparkles update --store ./db --dry-run --file rename-department.ru
```

Terminal commands also accept `--branch` and `--at` to inspect isolated branches or historical commits directly.

The [instance commands](../USAGE.md#named-instances) register catalogs and remote
deployments in the unified configuration. Use `sparkles instance list` to check each
environment and its source file before selecting a target with `--profile NAME`.

## Offline file tools

Sparkles validates syntax, converts between RDF 1.2 serializations, compares graphs up to blank-node isomorphism, and checks SPARQL query or update syntax without creating a database directory.

```sh
sparkles tools convert --validate catalog.ttl
sparkles tools convert catalog.ttl --output nt > catalog.nt
sparkles tools compare catalog-v1.ttl catalog-v2.ttl
sparkles tools parse-query --file queries/active-services.rq
sparkles tools parse-update --file updates/retire-node.ru
```

To map Jena command names such as riot, rset, rsparql, and rupdate to their Sparkles equivalents, run `sparkles help --search`; see [CLI reference](../reference/cli.md) for the complete command list.

## Formatting

The formatter normalizes SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACL Compact Syntax while preserving comments and verifying that formatting changes no graph or query semantics.

```sh
sparkles tools fmt --write queries/ shapes/
sparkles tools fmt --sort data.nq
sparkles tools fmt --canonicalize data.nq
```

Sorting and canonicalization run as separate modes. Passing `--canonicalize` emits RDFC-1.0 canonical N-Quads, overrides `--sort`, and strips comments. Store shared project formatting and prefix defaults in `.sparklesfmt.toml` at the repository root, and exclude generated files in `.sparklesfmtignore`.

In CI, fail builds when files need formatting and print a unified diff:

```sh
sparkles tools fmt --check --diff queries/ shapes/
```

## Semantic linting

The linter checks SPARQL queries, updates, RDF graphs, and SHACL shapes, including SPARQL embedded in SHACL query predicates. It flags unused or undefined prefixes, misspelled variables, cartesian products, and redundant datatypes.

```sh
sparkles tools lint --fix queries/ shapes/
sparkles tools lint --strict --format json queries/ shapes/
```

Safe automated rewrites run with `--fix`, and `--strict` promotes warnings to build-failing errors. Override individual rule severities per project in the `[lint]` section of `.sparklesfmt.toml`.

## Completions, man pages, and OpenAPI

Export shell completions (bash, zsh, fish, elvish, and powershell), man pages, and the OpenAPI 3.1 HTTP specification directly from the binary:

```sh
sparkles tools completions bash > ~/.local/share/bash-completion/completions/sparkles
sparkles tools man --dir ~/.local/share/man/man1
sparkles tools openapi --format yaml > openapi.yaml
```

### Tradeoffs and limits

- **Single-writer lock:** opening a local directory with a writing CLI command fails while `sparkles serve` holds `sparkles.lock`; target `--server` for live datasets.
- **Linter input bounds:** `sparkles tools lint` reads whole files into memory, refuses inputs above `--max-bytes`, and skips embedded SHACL checks in N-Triples, N-Quads, ambiguous blank nodes, or JSON-LD expansions above 4×.

### Reference

- **Full command and flag reference:** [CLI reference](../reference/cli.md) lists every subcommand, global option, and exit code.
- **Configuration files:** [Config, flags, and environment](../reference/configuration.md) documents `.sparklesfmt.toml` options and environment variables.
- **Editor workflows:** [Editor integration and LSP](editor-integration.md) connects `sparkles tools lsp` and `sparkles tools fmt` to Neovim, Helix, Emacs, and VS Code.
