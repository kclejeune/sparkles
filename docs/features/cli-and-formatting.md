---
description: Single-binary CLI for local and remote datasets, RDF 1.2 file conversion and graph comparison, formatting, semantic linting, completions, and OpenAPI export.
---

# CLI, formatting, and linting

One `sparkles` binary runs the server, queries local or remote datasets, converts and diffs RDF files, formats graphs and queries, and checks projects in CI. The same formatter, linter, and query engine back local shells, editors, CI pipelines, and the browser UI.

## Local and remote dataset targeting

Dataset subcommands target either a local directory (`--loc`) or a running HTTP server (`--server` with a dataset name or environment variables). Local writes hold an exclusive `sparkles.lock` on the directory, so live datasets served by `sparkles serve` are queried and updated over HTTP.

Load a local file, run a query, and preview an update without committing:

```sh
sparkles load --create --loc ./db catalog.ttl
sparkles query --loc ./db \
  'SELECT ?class (COUNT(*) AS ?n) WHERE { ?s a ?class } GROUP BY ?class ORDER BY DESC(?n)'
sparkles update --loc ./db --dry-run --file rename-department.ru
```

Terminal commands also accept `--branch` and `--at` to inspect isolated branches or historical commits directly.

## Standalone RDF and SPARQL file tools

Sparkles validates syntax, converts between RDF 1.2 serializations, compares graphs up to blank-node isomorphism, and checks SPARQL query or update syntax without creating a database directory.

```sh
sparkles convert --validate catalog.ttl
sparkles convert catalog.ttl --output nt > catalog.nt
sparkles compare catalog-v1.ttl catalog-v2.ttl
sparkles qparse --file queries/active-services.rq
sparkles uparse --file updates/retire-node.ru
```

The standalone file tools also accept Jena-compatible subcommand aliases such as `rset`, `rsparql`, and `rupdate` so existing Jena shell scripts move over with minimal changes; see [CLI reference](../reference/cli.md) for the complete list.

## Formatting with `sparkles fmt`

The formatter normalizes SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACL Compact Syntax while preserving comments and verifying that formatting changes no graph or query semantics.

```sh
sparkles fmt --write queries/ shapes/
sparkles fmt --sort data.nq
sparkles fmt --canonicalize data.nq
```

Sorting and canonicalization run as separate modes because `--canonicalize` produces RDFC-1.0 canonical N-Quads, overrides `--sort`, and strips comments. Store shared project formatting and prefix defaults in `.sparklesfmt.toml` at the repository root, and ignore generated files in `.sparklesfmtignore`.

In CI, fail builds when files need formatting and print a unified diff:

```sh
sparkles fmt --check --diff queries/ shapes/
```

## Semantic linting in CI

The linter inspects SPARQL queries, updates, RDF graphs, and SHACL shapes (including SPARQL embedded inside SHACL query predicates) for common bugs such as unused or undefined prefixes, misspelled variables, cartesian products, and redundant datatypes.

```sh
sparkles lint --fix queries/ shapes/
sparkles lint --strict --format json queries/ shapes/
```

Safe automated rewrites run when `--fix` is passed, while `--strict` promotes warnings to build-failing errors. Individual rule severities can be overridden per project in the `[lint]` section of `.sparklesfmt.toml`.

## Completions, man pages, and OpenAPI

Export shell completions (bash, zsh, fish, elvish, and powershell), man pages, and the OpenAPI 3.1 HTTP specification directly from the binary:

```sh
sparkles completions bash > ~/.local/share/bash-completion/completions/sparkles
sparkles man --dir ~/.local/share/man/man1
sparkles openapi --format yaml > openapi.yaml
```

### Tradeoffs and limits

- **Single-writer lock:** opening a local directory with a writing CLI command fails while `sparkles serve` holds `sparkles.lock`; target `--server` for live datasets.
- **Linter input bounds:** `sparkles lint` reads whole files into memory, refuses inputs above `--max-bytes`, and skips embedded SHACL checks in N-Triples, N-Quads, ambiguous blank nodes, or JSON-LD expansions above 4×.

### Reference and next steps

- **Full command and flag reference:** [CLI reference](../reference/cli.md) lists every subcommand, global option, and exit code.
- **Configuration files:** [Config, flags, and environment](../reference/configuration.md) documents `.sparklesfmt.toml` options and environment variables.
- **Editor workflows:** [Editor integration and LSP](editor-integration.md) connects `sparkles lsp` and `sparkles fmt` to Neovim, Helix, Emacs, and VS Code.
