---
description: Select a target, run the Sparkles CLI, and interpret command output and exit codes.
---

# CLI reference

`sparkles help --all` lists the installed commands. The standard build has 22 top-level
commands and 280 operations. Feature selection can reduce that set. Use
`sparkles help --search TERM` to find a path and `sparkles help graph mapping apply`
to inspect its arguments. The [usage guide](../USAGE.md) and
[CLI guide](../features/cli-and-formatting.md) cover common workflows.

`sparkles help --all --format json` returns a versioned document with command paths,
flags, descriptions and exit codes. With `--format jsonl`, the last record summarizes
the exit codes. Paths in these reports omit the executable name.

## Local CLI vs. Server CLI

Select one target for each operation. The command's help lists the targets it accepts.

| Target | Selection | Behaviour |
|---|---|---|
| Local database | `--store PATH` | Opens the directory with an exclusive database lock. Stop any server that owns it first. |
| Stopped catalog | `--data-dir DIR --dataset NAME` | Resolves the registered persistent dataset in the catalog. |
| Standalone RDF input | `--input FILE` | Reads data into a temporary store for the query. |
| Live Sparkles server | `--server URL --dataset NAME` | Uses the server's registered dataset and permissions. |
| [Named instance](../USAGE.md#named-instances) | `--profile NAME` before the command, or `--server @NAME` for a remote. | Resolves the catalog or deployment and its optional dataset. |
| External SPARQL service | `--endpoint URL` | Sends a query or update to the specified endpoint. |

An explicit local target takes precedence over `SPARKLES_SERVER`. The server and dataset
defaults for remote queries are `SPARKLES_SERVER` and `SPARKLES_DATASET`. Use
`sparkles auth login` or `SPARKLES_TOKEN` for authentication. The CLI refuses to
send credentials over plain HTTP outside loopback unless `--insecure-http` is set.

[`sparkles ui`](../USAGE.md#workbench-launch) accepts a profile, server, catalog
directory or store. Use `--desktop` or `--browser` to require a launcher.
[`sparkles auth migrate --server @NAME`](../USAGE.md#saved-logins) moves an
existing login to the preferred provider without changing its server default.

## Global store and engine options

Global options can precede or follow a command. Store options apply when the command
opens a database. The help for each operation lists the relevant options.

| Flag | Default | Scope and behaviour |
|---|---|---|
| `--memory-profile default\|small` | `default` | Sets cache and query memory defaults from host or cgroup memory. Explicit flags override these defaults. |
| `--cache-mb N` | `1024` (`small`: `256`) | Process-wide storage block cache in MiB. |
| `--result-cache-mb N` | `256` (`small`: `64`) | Query result cache in MiB (`0` disables). |
| `--derived-table-cache-mb N` | `256` (`small`: `64`) | Shared demand-reasoning derived table cache in MiB (`0` disables). |
| `--history-cache-mb N` | `512` (`small`: `128`) | Past-state cache in MiB for point-in-time (`--at`) reads. |
| `--vector-memory-mb N` | 25% RAM (max `4096`) | Per-generation packed vector and HNSW memory cap in MiB. |
| `--service-cache-mb N` | `64` (`small`: `16`) | `SERVICE <cache:...>` budget. `--service-cache-ttl` `3600` s, `--service-cache-disk-mb` `256` MiB, `--service-cache-mgmt`. |
| `--algo-threads N` | `0` (half cores) | Graph-algorithm pool threads. `--algo-max-threads-per-call` `4`, `--algo-cache-mb` `256`, `--algo-exact-betweenness-max` `100000`. |
| `--union-default-graph` | off | Treats the default graph as the union of all named graphs. |
| `--aggregate-errors MODE` | `jena` | Sets aggregate error handling to `jena`, `sparkles`, or `spec`. |
| `--branch NAME` | `main` | Target branch for `query`, `update`, `load`, `dump`, `log`, `diff`, `branch snapshot`, `dataset compact`, `dataset stats`, `dataset clone`, `backup create`. |
| `--no-validate` | off | Skips write-time SHACL or ShEx validation on local `load`, `update`, and `graph reason run`. |
| `--commit-digests` | off | Persists a change digest on every local commit (sticky once enabled on a database). |
| `--no-change-log` | off | Disables change-log recording unless dataset settings enable it (`--change-log-mb 1024`). |
| `--history-max-generations N` | `8` | Old index generations retained by named snapshots per dataset. |
| `--max-snapshots N` | `256` | Maximum named snapshots per dataset. |
| `--max-branches N` | `64` | Maximum branches per dataset including `main`. `--max-branch-depth` caps linked WAL segments before materializing. |
| `--max-prefixes N` | `10000` | Maximum stored namespace prefixes per dataset (`0` is unlimited). |
| `--no-patterns` | off | Skips predicate pattern tables in new generations (`--pattern-memory-mb` caps build memory up to `1024` MiB). |
| `--vocab-codec front\|fsst` | existing codec | Vocabulary compression codec for newly built generations. |
| `--geo-crs FILE` | built-in CRSs | Custom projected GeoSPARQL CRS JSON (`SPARKLES_GEO_CRS`). |
| `--log-format text\|json` | `text` | Diagnostic log format written to standard error. |
| `--non-interactive` | off | Refuses interactive prompts, editor launches, or browser sign-ins. |

## Server, datasets, and operations

`serve --data-dir DIR` opens a server catalog. Use `--mount NAME=PATH` to attach a
database or `--mem NAME` to serve an in-memory dataset. Repeat a mount for each database.

```sh
sparkles serve --data-dir catalog --mount books=./books
sparkles server live --server http://localhost:3030
sparkles server ready --server http://localhost:3030
sparkles dataset list --server http://localhost:3030 --format json
```

Configuration commands validate plans, inspect resolved provenance, and manage settings:

- **Offline plans:** `config check --config FILE` validates a server plan, `config show --effective --config FILE` reports field provenance, and `config import fuseki FILE --check` previews a Fuseki import.
- **Live server settings:** `config show`, `config diff`, `config set`, `config edit`, and `config reset` target `--dataset NAME` or `--scope server`.
- **Local validation settings:** `config show validation --store PATH`, `config set validation`, and `config reset validation` manage local write guards.

### Query and task monitoring

`server queries list` reports active queries and `server queries cancel` cancels a
query. `server tasks list`, `server tasks show` and `server tasks cancel` manage
background tasks. Each takes the server base URL with `--server`.

## Data, queries, and updates

`load`, `update` and `patch` require an existing local store unless `--create` is set.
Queries and updates take inline text or `--file PATH`. A single `-` reads standard input.
For a load or patch, `--input-format` specifies the syntax of standard input.

```sh
sparkles load --create --store books --input-format ttl - < books.ttl
sparkles query --store books --format json 'ASK { ?s ?p ?o }'
sparkles update --store books --dry-run --file changes.ru
sparkles dump --store books --format nq
```

`--format` selects the output representation. A query can produce standard SPARQL
results or RDF according to the query form. For a supported write, `--dry-run` previews
the changes. A command that cannot preview the operation refuses the request.
`--non-interactive` disables interactive prompts and editors. Destructive commands
that require confirmation accept `--yes`.

### Progress on stderr

Progress and diagnostics go to standard error. Standard output remains available for
results and machine-readable reports. Commands that display progress accept `--quiet`.

## Versioning, history, and backups

`log` lists commits and `log --changes` reads the change history. `diff --from REF --to REF`
compares revisions. The default destination is the head. `branch` manages branches,
merges, reverts and cherry-picks. `branch snapshot` manages snapshots and
`branch git` handles Git exchange.

`dump --store PATH --output-dir DIR` writes an N-Quads backup. `backup repo` manages
repositories. `backup create`, `backup list`, `backup verify` and `backup restore`
operate on repository backups. `dataset archive export` and `dataset archive import`
transfer database archives.

## Ontologies, reasoning, validation, search, and AI

| Group | Operations |
|---|---|
| `graph ontology`, `graph reason` | Inspect ontology entities, check axioms, materialize inferences and explain results. |
| `graph validate shacl`, `graph validate shex` | Validate data or parse a schema with `--parse-only --file FILE`. |
| `graph stored`, `graph mapping`, `graph view` | Manage stored queries, mappings and views. |
| `graph graphql`, `graph cypher`, `graph algo` | Run graph queries and algorithms. |
| `index text`, `index geo`, `index vector` | Build and inspect search indexes. |
| `ai` | Run `ask`, `ingest`, `memory`, `graphrag`, `models` and `mcp` operations. |

## Formatting, linting, editor, and file tools

`tools fmt`, `tools lint` and `tools lsp` provide formatting, diagnostics and editor
support. `tools parse-query` and `tools parse-update` check SPARQL. `tools convert`,
`tools compare` and `tools map render` process files. `tools completions`, `tools man`,
`tools version` and `tools openapi` describe the installation.

## Exit codes

A completed query exits with status 0, including an ASK result of false. Status 1
usually indicates an operation failure and status 2 a usage error. Some commands
assign a specific meaning to a nonzero status.

| Status | Meaning |
|---|---|
| 1 | A check found errors, a preview was refused or an operation failed. |
| 2 | Argument validation failed, a branch operation found conflicts or `dataset verify` reported warnings only. |
| 3 | A local write guard rejected the commit. |
| 4 | The producer failed after emitting part of a result stream. |
| 130 | An interrupt stopped a running operation. |
