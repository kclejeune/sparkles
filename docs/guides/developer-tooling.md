---
description: Query, format, lint and compare RDF from a terminal, connect an editor, check a project in CI and choose a library.
---

# CLI and developer tooling

One `sparkles` binary serves the database and runs the terminal tools to query, format,
lint and compare RDF. The same formatter, linter and query engine power local shells,
editors and CI pipelines.

```mermaid
flowchart TD
    cfg[".sparklesfmt.toml"] --> core["Shared Sparkles Core (fmt, lint, engine)"]
    core --> cli["Terminal CLI"]
    core --> lsp["LSP server"]
    core --> ci["CI checks"]
    core --> srv["HTTP server and UI"]
```

## Data commands

### Local databases

Query a file without starting a server by loading it into a local directory.

```sh
sparkles load --create --loc ./db catalog.ttl
sparkles query --loc ./db \
  'SELECT ?class (COUNT(*) AS ?n) WHERE { ?s a ?class } GROUP BY ?class ORDER BY DESC(?n)'
```

Preview an update to inspect added and removed statements before writing.

```sh
sparkles update --loc ./db --dry-run --file rename-department.ru
```

A running server locks its data directory, so live datasets are queried over HTTP. See
[target selection](../reference/cli.md#target-selection-and-ownership).

### File conversion and comparison

Validate syntax, convert serializations or diff graphs without creating a database. Graph
comparison ignores line order and blank-node renaming.

```sh
sparkles convert --validate catalog.ttl
sparkles convert catalog.ttl --output nt > catalog.nt
sparkles compare catalog-v1.ttl catalog-v2.ttl
```

The [file tools](../USAGE.md#file-tools) also accept Jena command names.

## Formatting and linting

### Formatter

Format SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD and SHACL Compact Syntax while
preserving comments and verifying identical meaning.

```sh
sparkles fmt --write queries/
sparkles fmt --sort data.nq
sparkles fmt --canonicalize data.nq
```

Project defaults live in `.sparklesfmt.toml`. See [formatting](../USAGE.md#formatting) for
every option and streaming limit.

### Linter

Catch mistakes that still parse, such as cartesian products and misspelled variables, and
apply safe meaning-preserving fixes.

```sh
sparkles lint queries/ shapes/
sparkles lint --fix queries/
```

See the [rule list](../USAGE.md#linting) for default severities and `[lint]` overrides.

### Project checks in CI

Fail builds on unformatted files or lint errors. Strict mode promotes warnings to errors.

```sh
sparkles fmt --check --diff queries/ shapes/
sparkles lint --strict --format json queries/ shapes/
```

## Editors and shells

### Language server

Editors receive live formatting, lint diagnostics, quick fixes and prefix completion from
the stdio language server. See [editor setup](../editors.md) for Neovim, Helix, Emacs and
VS Code.

### Completions and man pages

Install shell completions generated from the binary's CLI definitions, or export man pages
and the OpenAPI 3.1 contract.

```sh
sparkles completions bash > ~/.local/share/bash-completion/completions/sparkles
sparkles completions zsh > ~/.zfunc/_sparkles
sparkles completions fish > ~/.config/fish/completions/sparkles.fish
sparkles man --dir ~/.local/share/man/man1
sparkles openapi --format yaml > openapi.yaml
```

Scripts exist for `elvish` and `powershell` too. See
[completions and man pages](../USAGE.md#shell-completions-and-man-pages) for extra paths.

## Libraries and clients

[Bindings and clients](../reference/bindings.md) cover Rust, Python, the JVM and
JavaScript for embedded engines or [HTTP clients](../reference/http-api.md). See the
[integrations guide](../integrations/README.md) to compare them.

## Command reference

- [CLI reference](../reference/cli.md) lists commands by area.
- [Usage manual](../USAGE.md#command-line-tools) documents flags and examples.
- [Formats and tooling](../querying/formats-and-tooling.md) lists supported syntaxes.
