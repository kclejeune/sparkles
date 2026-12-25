---
description: Query, format, lint and compare RDF from a terminal, connect an editor, check a project in CI and choose a library.
---

# CLI and developer tooling

Queries, shapes and ontologies change like source code and benefit from the same checks. One
`sparkles` binary runs the server and the terminal tools to load, query, format, lint and
compare RDF. The same formatter, linter and engine back the CLI, the language server and
build pipelines.

## Data commands

### Local databases

A local database lets you query a file without starting a server. Load the file into a new
directory and count resources by class.

```sh
sparkles load --create --loc ./db catalog.ttl
sparkles query --loc ./db \
  'SELECT ?class (COUNT(*) AS ?n) WHERE { ?s a ?class } GROUP BY ?class ORDER BY DESC(?n)'
```

Preview an update before committing it to see added and removed statements while leaving the
database unchanged.

```sh
sparkles update --loc ./db --dry-run --file rename-department.ru
```

A running server holds an exclusive lock on its data directory, so commands reach live data
over HTTP. See [target selection](../reference/cli.md#target-selection-and-ownership).

### File conversion and comparison

Syntax validation catches broken exports before they reach a database, and conversion
rewrites them for downstream tools. Neither step needs a database.

```sh
sparkles convert --validate catalog.ttl
sparkles convert catalog.ttl --output nt > catalog.nt
```

Plain text diffs report reordered lines and renamed blank nodes. Graph comparison ignores
both and reports only the statements that differ.

```sh
sparkles compare catalog-v1.ttl catalog-v2.ttl
```

The [file tools](../USAGE.md#file-tools) also accept Jena's command names.

## Formatting and linting

### Formatter

Consistent formatting keeps layout noise out of reviews. The formatter covers SPARQL, Turtle,
TriG, N-Triples, N-Quads, JSON-LD and SHACL Compact Syntax. It preserves comments and
checks that the parsed meaning stays unchanged.

```sh
sparkles fmt --write queries/
```

For deterministic line-oriented diffs, sort or canonicalize N-Triples and N-Quads before
committing.

```sh
sparkles fmt --sort data.nq
sparkles fmt --canonicalize data.nq
```

A `.sparklesfmt.toml` file sets line width, indentation and prefix rules for a project. The
[formatting manual](../USAGE.md#formatting) lists every option and streaming limit.

### Linter

Valid syntax can still contain bugs. A pattern that shares no variable with its neighbours
multiplies result rows, and a misspelled variable yields an empty column. The linter flags
both with file, line and column positions.

```sh
sparkles lint queries/ shapes/
sparkles lint --fix queries/
```

Automatic fixes apply only edits that preserve semantics, such as removing unused prefixes
or normalizing language-tag case. The [rule list](../USAGE.md#linting) gives default
severities, and `.sparklesfmt.toml` overrides them under `[lint]`.

### Project checks in CI

Fail a build when files are unformatted or have lint findings. Both commands return a
non-zero exit status on failure, and strict mode promotes warnings to errors.

```sh
sparkles fmt --check --diff queries/ shapes/
sparkles lint --strict --format json queries/ shapes/
```

## Editors and shells

### Language server

Editors can surface formatter output and lint diagnostics while you type. The language
server formats on request, offers quick fixes and completes prefixes from built-ins, local
configuration or a remote dataset. [Editor setup](../editors.md) covers Neovim, Helix,
Emacs and VS Code.

### Completions and man pages

Shell completions finish subcommands, flags and fixed option values directly from the
binary's CLI definition. Install them where the shell reads completions.

```sh
sparkles completions bash > ~/.local/share/bash-completion/completions/sparkles
sparkles completions zsh > ~/.zfunc/_sparkles
sparkles completions fish > ~/.config/fish/completions/sparkles.fish
```

Scripts exist for `elvish` and `powershell` too. Generate manual pages or the OpenAPI 3.1
contract from the same binary.

```sh
sparkles man --dir ~/.local/share/man/man1
sparkles openapi --format yaml > openapi.yaml
```

The [completions manual](../USAGE.md#shell-completions-and-man-pages) covers additional
shell paths and Nix package defaults.

## Libraries and clients

[Bindings and clients](../reference/bindings.md) cover Rust, Python, the JVM and
JavaScript. Bindings embed the engine inside an application process, and clients talk to a
server over [HTTP](../reference/http-api.md). The
[integrations guide](../integrations/README.md) compares the trade-offs between embedded
and remote use.

## Command reference

- [CLI reference](../reference/cli.md) lists each command by area.
- [Usage manual](../USAGE.md#command-line-tools) documents every flag with examples.
- [Formats and tooling](../querying/formats-and-tooling.md) lists supported syntaxes.
