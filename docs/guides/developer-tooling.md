---
description: Query, format, lint and compare RDF from a terminal, connect an editor, check a project in CI and choose a library.
---

# CLI and developer tooling

One `sparkles` binary serves the database and runs the terminal tools. The same formatter,
linter and query engine drive local shells, editors, CI pipelines and the browser UI.

```mermaid
flowchart TD
    cfg[".sparklesfmt.toml"] --> core["Shared Sparkles Core (fmt, lint, engine)"]
    core --> cli["Terminal CLI"]
    core --> lsp["LSP server"]
    core --> ci["CI checks"]
    core --> srv["HTTP server and /ui/"]
```

## Data commands

Load a file into a local directory to query it without starting a server, or pass
`--dry-run` on updates to inspect added and removed triples before committing.

```sh
sparkles load --create --loc ./db catalog.ttl
sparkles query --loc ./db \
  'SELECT ?class (COUNT(*) AS ?n) WHERE { ?s a ?class } GROUP BY ?class ORDER BY DESC(?n)'
sparkles update --loc ./db --dry-run --file rename-department.ru
```

A running server holds an exclusive lock on its data directory, so live datasets are
queried over HTTP. Validate syntax, convert serializations or compare graphs (ignoring
line order and blank-node renaming) without creating a database.

```sh
sparkles convert --validate catalog.ttl
sparkles convert catalog.ttl --output nt > catalog.nt
sparkles compare catalog-v1.ttl catalog-v2.ttl
```

The [file tools](../USAGE.md#file-tools) also accept Jena command names, and the
[CLI reference](../reference/cli.md#target-selection-and-ownership) covers target flags.

## Formatting and linting

The formatter normalizes SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD and SHACL
Compact Syntax while preserving comments and verifying unchanged meaning. The linter
flags semantic pitfalls such as cartesian products and misspelled variables, and applies
safe fixes.

```sh
sparkles fmt --write queries/
sparkles fmt --sort data.nq
sparkles fmt --canonicalize data.nq
sparkles lint --fix queries/ shapes/
```

Sorting and canonicalization run separately because `--canonicalize` overrides `--sort`
and drops comments. Project defaults belong in `.sparklesfmt.toml`.

In CI, fail builds on unformatted files or lint errors; add `--strict` to turn warnings
into errors.

```sh
sparkles fmt --check --diff queries/ shapes/
sparkles lint --strict --format json queries/ shapes/
```

See [formatting](../USAGE.md#formatting) for streaming limits and
[linting](../USAGE.md#linting) for default severities and `[lint]` overrides.

## Editors, completions and contracts

### Language server

The stdio language server provides live formatting, diagnostics, quick fixes and prefix
completion for Neovim, Helix, Emacs and VS Code; see [editor setup](../editors.md).

### Completions and man pages

Export shell completions (bash, zsh, fish, elvish and powershell), man pages and the
OpenAPI 3.1 contract directly from the binary.

```sh
sparkles completions bash > ~/.local/share/bash-completion/completions/sparkles
sparkles man --dir ~/.local/share/man/man1
sparkles openapi --format yaml > openapi.yaml
```

## Status and limits

CLI query, update, check and map compatibility checks pass for selected outputs, channels
and exit statuses. The linter reads whole files, refuses inputs above `--max-bytes`, and
skips embedded SHACL in N-Triples, N-Quads, ambiguous blank nodes or JSON-LD expansions
above 4x. See [querying limits](../guides-limitations.md#querying) and
[CLI reference](../reference/cli.md).

For application integration, see [bindings and clients](../reference/bindings.md) and the
[integrations guide](../integrations/README.md).
