---
description: Query, format, lint and compare RDF from a terminal, connect an editor, check a project in CI and choose a library.
---

# CLI and developer tooling

Queries, shapes and ontologies change like source code, so they need the same care. One
binary holds the database server and the tools to query, format, check and compare RDF.
The same formatter, linter and query engine work in a terminal, an editor and a build
pipeline.

## Data commands

### Local databases

A local database answers questions about a file without a server. Load the file, then ask
which classes it contains.

```sh
sparkles load --create --loc ./db catalog.ttl
sparkles query --loc ./db \
  'SELECT ?class (COUNT(*) AS ?n) WHERE { ?s a ?class } GROUP BY ?class ORDER BY DESC(?n)'
```

A preview shows what an update would add and remove, and leaves the data as it was.

```sh
sparkles update --loc ./db --dry-run --file rename-department.ru
```

A running server owns its database directory, so commands reach that data over HTTP. See
[target selection](../reference/cli.md#target-selection-and-ownership).

### File conversion and comparison

A syntax check finds a broken export before it reaches a database. A conversion turns it
into the format that another tool expects. Neither needs a database.

```sh
sparkles convert --validate catalog.ttl
sparkles convert catalog.ttl --output nt > catalog.nt
```

A text diff of two RDF files reports reordered lines and renamed blank nodes. A graph
comparison ignores both and lists the statements that differ.

```sh
sparkles compare catalog-v1.ttl catalog-v2.ttl
```

The [file tools](../USAGE.md#file-tools) also accept Jena's command names.

## Formatting and linting

### Formatter

A shared format keeps layout changes out of reviews. The formatter handles SPARQL, Turtle,
TriG, N-Triples, N-Quads, JSON-LD and SHACL Compact Syntax. It keeps comments and checks
that the meaning is unchanged.

```sh
sparkles fmt --write queries/
```

A `.sparklesfmt.toml` file sets width, indentation and prefix handling for a project. The
[formatting manual](../USAGE.md#formatting) lists the options.

### Linter

Some mistakes still parse. A pattern that joins with nothing multiplies the results, and a
misspelled variable returns an empty column. The linter reports both with their position.

```sh
sparkles lint queries/ shapes/
sparkles lint --fix queries/
```

The second command applies only the edits that keep the meaning. The
[rule list](../USAGE.md#linting) gives each default severity, and the project's
configuration file can change it.

### Project checks in CI

A pipeline can refuse a change that is unformatted or has lint findings. Both commands
return a non-zero status in that case.

```sh
sparkles fmt --check queries/ shapes/
sparkles lint --strict queries/ shapes/
```

Strict mode makes a warning fail the run as well.

## Editors and shells

### Language server

An editor can show the same findings while a query is being written. The language server
formats on request, reports lint findings, offers quick fixes and completes prefixes.
[Editor setup](../editors.md) covers Neovim, Helix, Emacs and VS Code.

### Completions and man pages

Shell completion finds commands and options without leaving the prompt. This command
installs it for fish.

```sh
sparkles completions fish > ~/.config/fish/completions/sparkles.fish
```

Scripts exist for bash, zsh, elvish and PowerShell too. The
[completions manual](../USAGE.md#shell-completions-and-man-pages) gives the path for each
shell and explains how to write man pages.

## Libraries and clients

[Bindings and clients](../reference/bindings.md) cover Rust, Python, the JVM and
JavaScript. A binding can open a database inside the application, and a client calls a
server over [HTTP](../reference/http-api.md). The
[integrations guide](../integrations/README.md) compares them.

## Command reference

- [CLI reference](../reference/cli.md) lists each command by area.
- [Usage manual](../USAGE.md#command-line-tools) has every flag with examples.
- [Formats and tooling](../querying/formats-and-tooling.md) lists the syntaxes that each
  tool reads and writes.
