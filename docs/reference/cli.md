---
description: Command reference for the sparkles CLI, covering subcommands by domain, global store options, targeting rules, and exit codes.
---

# CLI reference

The `sparkles` binary runs the HTTP server and all CLI tools for loading, querying,
validating, versioning and administering RDF stores. Commands that open a database
acquire `sparkles.lock` and conflict with a live server on the same directory; pass
`--server` and `--dataset` to target a running server instead. Full examples live in
[USAGE.md](../USAGE.md) and [ENVIRONMENT.md](../ENVIRONMENT.md).

## Target selection and ownership

An explicit local path overrides remote environment variables. `load` and `index vector`
reject a second destination. With `memory` and `graphrag`, `--dataset` labels a local
store. Local `update`, `load` and `patch` require an existing store unless `--create` is
set.

Queries and updates take one source: inline text or `--file PATH` (`-` reads stdin, at
most once per command, including `memory query` and `memory assert`). Local write,
memory assertion and import JSON receipts report `target` and `branch`.

`load --format ttl -` reads Turtle from stdin and `patch --format binary -` reads RDF
Thrift; both accept `--receipt jsonl` locally and remotely. Remote stdin is single-use
unless `--replay-stdin` stages it for retries (see
[loading RDF](../USAGE.md#load-and-query-rdf) for compression, `--max-stage-bytes` and
transaction boundaries).

| Target mode | Flags and environment | Ownership and locking |
|---|---|---|
| Local persistent store | `--loc PATH` (optional `--branch NAME`) | Holds `sparkles.lock` unless marked read-only metadata. |
| Local in-memory files | `--data FILE...` (`query`, `schema`, `shacl`, `shex`) | Transient store; no directory lock. |
| Remote server | `--server URL` (`SPARKLES_SERVER`), `--dataset NAME` | HTTP using `SPARKLES_TOKEN` or `sparkles auth login`. |
| Catalog directory | `--data DIR` (`serve`, `migrate`, `secrets`), `--data-dir DIR` (`dataset`) | Server registry and persistent stores. |

Credentials refuse plain non-loopback HTTP unless `--insecure-http` is passed.
The rule covers credentials in the URL of `rsparql --service` and `rupdate --service`,
which are sent as `--user` sends them. HTTPS connections to a server take a
[TLS profile](../USAGE.md#tls-profiles) and a
[client certificate](../USAGE.md#connecting-with-a-client-certificate) through
`--tls-profile`, `--tls-identity`, `--tls-pkcs11-module` and `--tls-pkcs11-uri`.

## Global options

Global flags appear before or after the subcommand and apply only to commands that open a
store or run `serve`. File-only and remote commands (`auth`, `check`, `fmt`, `lint`,
`lsp`, `openapi`, `ping`, `running`, `tasks`) ignore them.

| Flag | Default | Scope and behaviour |
|---|---|---|
| `--memory-profile default\|small` | `default` | Selects cache and query-memory defaults; explicit flags override. Scales to host/cgroup headroom. |
| `--cache-mb N` | `1024` (`small`: `256`) | Process-wide block cache in MiB. |
| `--result-cache-mb N` | `256` (`small`: `64`) | Query result cache in MiB (`0` disables). |
| `--derived-table-cache-mb N` | `256` (`small`: `64`) | Retained demand-reasoning table budget in MiB. |
| `--history-cache-mb N` | `512` (`small`: `128`) | Past-state cache in MiB for point-in-time reads. |
| `--vector-memory-mb N` | `4096` | Per-generation packed vector and HNSW limit in MiB. |
| `--service-cache-mb N` | `64` (`small`: `16`) | `SERVICE <cache:...>` budget; `--service-cache-ttl` `3600` s, `--service-cache-disk-mb` `256` MiB. |
| `--algo-threads N` | `0` (half cores) | Graph-algorithm pool; `--algo-max-threads-per-call` `4`, `--algo-cache-mb` `256`. |
| `--union-default-graph` | off | Treats the default graph as the union of named graphs. |
| `--aggregate-errors MODE` | `jena` | Aggregate error mode (`jena`, `sparkles`, `spec`). |
| `--branch NAME` | `main` | Branch for `query`, `update`, `load`, `dump`, `log`, `diff`, `snapshot`, `compact`, `stats`, `clone`, `backup create`. |
| `--no-validate` | off | Skips write-time validation on local `load`, `update`, `infer`. |
| `--commit-digests` | off | Persists a change digest on every local commit. |
| `--no-change-log` | off | Disables change log unless settings enable it (`--change-log-mb 1024`). |
| `--vocab-codec front\|fsst` | existing codec | Vocabulary codec for newly built generations. |
| `--geo-crs FILE` | built-in CRSs | Custom projected GeoSPARQL CRS JSON (`SPARKLES_GEO_CRS`). |
| `--log-format text\|json` | `text` | Diagnostic stderr format. |

See [serve options](../USAGE.md#serve-options) for `--max-snapshots`, `--max-branches`,
`--max-prefixes` and `--no-patterns`.

## Server, datasets, and operations

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `serve` | Run the HTTP server and web UI. | `--data DIR`, `--host 127.0.0.1`, `--port 3030`, `--auth-config FILE`, `--tls-cert`, `--tls-key`, `--read-only`. | Holds `sparkles.lock` on opened datasets. |
| `ping` | Check readiness via `GET /$/ready`. | `SERVER` (`127.0.0.1:3030`), `--path /$/ready`, `--timeout 4.0`, `--quiet`. | Remote HTTP; no lock. |
| `dataset` | `list`, `create`, `delete`, `rename`, `clone` datasets. | `--data-dir DIR` (stopped) or `--server URL`. | Catalog lock on `--data-dir`; HTTP otherwise. |
| `settings` | Inspect, edit, apply or check layered settings. | `--server URL`, `--dataset NAME`, `--global`, `check`, `edit`, `set`. | HTTP live; read-only local `check`. |
| `secrets` | Manage runtime model keys or rekey stopped stores. | `--server URL` (`list`, `set`, `unset`); `--data DIR` (`rekey`, `unseal`, `--secrets-key`, `--new-key`). | HTTP live; stopped server offline. |
| `auth` | `hash`, `gen-token`, `grant`, `check`, `login`, `logout`, `status`, `token`. | `--server URL`, `--config FILE`. | No lock; writes `$XDG_CONFIG_HOME/sparkles/credentials.toml`. |
| `check` | Verify files, indexes and WAL read-only. | `--loc PATH`, `--format text\|json`. | Read-only; safe beside live server. |
| `migrate` | Upgrade databases to current format versions. | `--data DIR` or `--loc PATH`, `--check` (dry run). | Exclusive stopped lock; `--check` read-only. |
| `compact` | Merge overlay updates into a new generation. | `--loc PATH`, `--if-due`, `--partial auto\|off\|always`, `--branch NAME`. | Exclusive lock on `--loc`. |
| `compaction` | Show or set automatic compaction thresholds. | `--loc PATH` or `--server URL --dataset NAME`. | Local lock or HTTP. |
| `quota` | Inspect, set or reset storage quota. | `--loc PATH` or `--server URL --dataset NAME`, `--max-mb N`, `--default`. | Local lock or HTTP. |
| `stats` | Print quad counts, generation metadata and disk use. | `--loc PATH`, `--patterns`, `--branch NAME`. | Local lock. |
| `replication` | `status`, `promote`, `demote`, `pause`, `resume`, `reseed`, `follow`. | `--server URL --dataset NAME`; offline `--loc PATH` (`status`, `promote`). | HTTP; `status --loc` read-only; `promote --loc` locks. |
| `notify` | Inspect notification delivery or send test events. | `--server URL`. | Remote HTTP. |
| `running` | List the queries a server is running, or cancel one (`list`, `cancel`). | `--server URL`, `--dataset NAME`, `--format table\|json`, `--watch`, `--interval 2`, `--quiet`. | Remote HTTP. |
| `tasks` | List, follow or cancel background tasks (`list`, `show`, `cancel`). | `--server URL`, `--dataset NAME`, `--active`, `--format table\|json`, `--watch`, `--interval 2`, `--quiet`. | Remote HTTP. |
| `config` | Convert or check Fuseki `config.ttl` / `shiro.ini` (`import fuseki`, `check fuseki`). | `PATH...`, `--out DIR`, `--check`, `--force`, `--shiro`, `--passwd`, `--format text\|json`. | Read-only; no lock. |

### Running queries and tasks

`running` and `tasks` list by default, so `sparkles running --watch` and
`sparkles running list --watch` are the same command. Both show what the caller may see,
which is every query and task for a server administrator. The options of a list follow
`list` when it is written out.

```bash
sparkles running --dataset wiki --watch
sparkles running cancel 0c2f6d1e
sparkles tasks --active
sparkles tasks show 7 --watch
sparkles tasks cancel 7
```

`running` prints the id, dataset, branch, principal, state, elapsed time, phase, rows and
memory of each query. Time and memory appear against the query's timeout and memory limit
when it has them. The text of a query is never shown. `running cancel ID` stops a query at
its next resource check. When several queries use one id, `--registration KEY` or
`--principal NAME` selects one, and `running --format json` lists the registrations.

`tasks` prints the id, kind, dataset, state, phase, progress, estimated time left, elapsed
time and whether the task accepts cancellation. A column shows a dash when the server does
not report its value, and the phase falls back to the task's message.
`tasks show ID --watch` follows a task until it ends, then prints it. It exits with status
1 when the task failed or was cancelled. `tasks cancel ID` exits with status 1 when the
task is unknown, has ended or does not accept cancellation.

Both commands check that an answer describes the query or task they asked about. An answer
that is not JSON, names another id or reports an unknown state is an error with status 1,
even when its HTTP status is a success.

`--watch` asks the server again every `--interval` seconds, from 0.1 to 3600. On a
terminal each table replaces the one before. Otherwise the tables follow one another, and
`--format json` writes one line for each refresh of a list.

Watching draws its progress on standard error, and only when that is a terminal. A list
gets a line with the time of its last refresh, and `tasks show --watch` keeps one line with
a progress bar. `-q` or `--quiet` suppresses both, while results and errors are still
printed. Ctrl-C erases the progress bar and ends the command with status 130. The task
keeps running on the server.

## Data, queries, and updates

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `load` | Bulk load RDF, CSV or TSV (`--create` for new local store). | `--loc PATH` or `--server URL --dataset NAME`, `--graph`, `--base`, `--key`, `--no-validate`, `--dry-run`, `--quiet`. | Write lock or HTTP upload. |
| `query` | Run SELECT, ASK, CONSTRUCT or DESCRIBE. | `--loc`, `--data`, or `--server --dataset`; `--results text\|json\|csv\|tsv\|xml\|sparkles`, `--memory-mb`, `--at`, `--live`, `--progress` (local). | Local lock on `--loc` only. |
| `update` | Execute SPARQL Update script or inline text. | `--loc` or `--server --dataset`, `--file`, `--dry-run`, `--message`. | Write lock or HTTP update. |
| `patch` | Apply RDF Patch files, one commit per file. | `--loc` or `--server --dataset`, `--dry-run`. | Write lock or HTTP patch. |
| `dump` | Export database or graph in any RDF syntax. | `--loc` or `--server --dataset`, `--format nq`, `--compress`, `--at`. | Local lock or HTTP. |
| `queries` | Stored SPARQL queries (`list`, `get`, `versions`, `put`, `delete`, `run`). | `--loc` or `--server --dataset`. | `list`/`get`/`versions` read-only; others lock or HTTP. |
| `views` | Manage incremental materialized views and their output graphs. | `--loc` or `--server --dataset`, `--as-graph`, `--graph`, `--declassify`, `--drop-graph`. | Local lock or HTTP. |
| `analysis` | Maintained analyses (`define`, `run`, `status`, `results`, `reconcile`). | `--loc` or `--server --dataset`; `--graph`, `--predicate`, `--plan FILE`, `--wait SECONDS`, `--format text\|json`. | Local lock or HTTP. |
| `graphql` | Run GraphQL or manage schema (`run`, `schema`). | `--loc PATH`. | `schema get`/`versions` read-only; others lock. |
| `cypher` | Run a read-only openCypher query or print its SPARQL form. | `--loc` or `--server --dataset`; `--file`, `--param NAME=JSON`, `--results`, `--sparql`, `--at`. | Read-only or HTTP. |
| `describe-settings` | Show or set DESCRIBE mode (`cbd`, `scbd`, `outgoing`). | `--loc` or `--server --dataset`. | Local lock or HTTP. |
| `source` | Browse, register and load checksum-pinned sources. | `--server URL`, `--dataset NAME`. | Remote HTTP. |
| `csv` | Convert CSV/TSV (`convert`) or emit CSVW (`mapping`). | Input file(s), `--base`, `--key`, `--format nt\|nq\|ttl`. | Read-only; no lock. |
| `map` | Run, validate, convert or draft R2RML/RML/YARRRML. | Mapping file; `--loc` or `--server --dataset` for stored mappings. | No lock for files; locks `--loc` if stored. |

A local `load` reports its progress on standard error. On a terminal it redraws one line
in place with a bar, the percentage, the phase, the number of quads and the predicted
remaining time. The messages that the loader logs for each phase are then hidden unless
`RUST_LOG` asks for them.

```text
[========>           ] 42% · indexing · 1.2M quads · eta 14s
```

A load of several files adds a line for each file above the line of the load. At most eight
files are shown, and fewer on a low terminal. Files that failed or are being parsed come
before waiting ones, and one more line counts all the files. The lines are replaced by the
line of the load when it is done.

```text
part-07.nt.gz [===============>    ] 78% · 9.1M quads · eta 3s
part-08.nt.gz [====>               ] 21% · 2.4M quads · eta 11s
part-09.nt.gz waiting
7 of 40 files done · 31 waiting
[=>                  ] 9% · parsing · 82.5M quads · eta 2m 05s
```

A terminal narrower than 50 columns or lower than 6 lines, or one whose `TERM` is `dumb` or
not set, shows the line of the load alone. Platforms other than Unix do the same.

When standard error is a file or a pipe, `load` prints a new line after two seconds or 5%
of progress instead. While several files are parsed, the line counts the files that are
done. The percentage and the prediction are left out while standard input
is parsed, since its size is not known. `--quiet` (`-q`) turns the progress and the loader's
messages off and keeps warnings, errors and the final summary line. Ctrl-C and
SIGTERM stop the command at once, and end the lines first when the terminal takes output.
A remote load prints no progress. Its server lists the load as a
[task](../API.md#load-progress).

### Progress on standard error

Other long-running commands draw the same line while they work, and standard output holds
only their results.

```text
[========>           ] 42% · uploading · 130.2 of 310.0 MB · 14 new blobs · 3 reused · eta 14s
```

| Commands | What the bar follows |
|---|---|
| `backup`, `backup create`, `restore`, `restore-server`, `restore-protected`, `verify` and `policy run`, `backup repo verify`, `gc` and `copy` | The operation itself, or the server's task with `--server`. A dump with `backup --loc --out` counts quads. |
| `dump` | Quads written, or bytes received with `--server`. The bar is left out when the dump goes to the terminal. |
| `compact`, `snapshot rebase`, `clone`, `dataset clone` | Quads and rows, or files copied. `dataset clone --server` follows the server's task. |
| `index text`, `index geo` and `index vector` with `build`, `create` or `rebuild` | The part of the index that is built. `index geo status` draws it too, since opening a database builds its spatial index in memory. |
| `infer`, `infer export`, `reason run`, `reason classify`, `ontology classify`, `ontology check`, `algo run`, `views put`, `views rebuild` | The phase. Only the write of `algo run --write-graph` counts its batches. |

The predicted time appears only for work with a known total, as
[Task progress](../API.md#task-progress) describes for the tasks of a server. The bar is
drawn when standard error is a terminal. In a file or a pipe these commands print no
progress, and `--quiet` (`-q`) turns the bar off on a terminal. `compact` hides its
informational log messages in both cases unless `RUST_LOG` asks for them.

## Versioning, history, and backups

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `branch` | `list`, `create`, `show`, `delete`, `protect` branches. `gate get`, `set` and `runs` manage the [suites that merges must pass](../USAGE.md#merge-gates). | `--loc` or `--server --dataset`. | Local lock or HTTP. |
| `merge` | Merge a source branch into `--into` (`main`). The `--gate-override-…` options [override a failing gate](../USAGE.md#merge-gates). | `--loc` or `--server --dataset`, source branch. | Write lock or HTTP. |
| `revert` | Undo an earlier commit with a new commit. | `--loc` or `--server --dataset`, commit selector. | Write lock or HTTP. |
| `cherry-pick` | Apply one commit from another branch. | `--loc` or `--server --dataset`, commit selector. | Write lock or HTTP. |
| `snapshot` | Manage snapshots and retention (`list`, `create`, `delete`, `history`, `retain`, `schedule`, `gc`, `catalog`). | `--loc PATH`, `--branch NAME`. | Local lock. |
| `log` | List commit metadata. | `--loc PATH`, `--branch`, `--limit 20`, `--at`, `--format text\|json`. | Read-only; safe beside live server. |
| `diff` | Quads added/removed between revisions (`N`, `commit:N`, `time:...`, `snapshot:NAME`, `head`). | `--loc PATH`, `FROM [TO]`, `--branch`, `--format diff\|json\|count\|patch\|patch-binary`. | Local lock. |
| `history` | Query change log across a commit range. | `--loc PATH`, `--from`, `--to`, `--op add\|remove`, `--limit 100`. | Local lock. |
| `clone` | Copy database with a fresh identity. | `--loc`, `--to DIR`, `--branch`, `--mode auto\|link\|rebuild`, `--inferences copy\|drop`, `--jobs copy\|drop` (`drop`). | Local lock on source. |
| `git` | `export`, `import`, `write-tree`, `verify` Git trees. | `--loc PATH` (or `--dir PATH` for `verify`). | Local lock; read-only on `verify`. |
| `backup` | N-Quads dumps (`--loc --out`) or repo backups (`create`, `list`, `show`, `restore`, `verify`, `delete`). | `--backup-config FILE` (`SPARKLES_BACKUP_CONFIG`), `--compress zstd`. | Local lock and repo lock. |
| `repo` | Administer backup repos (`add`, `key`, `list`, `show`, `test`, `verify`, `remove`, `gc`, `locks`). | `--backup-config FILE` (`SPARKLES_BACKUP_CONFIG`). | Repo lock on mutating ops. |

## Ontologies, reasoning, validation, and search

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| [`reason`](../reasoning/README.md#reasoning-from-the-command-line) | Materialize, classify, query, explain, diagnose, diff or clear inferences. | `--profile`, `--loc`, `--server --dataset`, ontology or data files. | Matches underlying `infer`, `ontology` or `query`. |
| `ontology` | OWL 2 summaries, axioms, profiles, edits and classifications. | `--loc`, `--server --dataset`, or file; `--graph`, `--no-imports`, `--mode lenient\|strict` (`lenient`), `--iri-mode strict\|lenient` (`strict`, `SPARKLES_IRI_MODE`). | Local lock, read-only file or HTTP. |
| `infer` | Materialize (`rdfs`, `rdfs-simple`, `owl-rl`, Jena rules), export, status or `--check`. | `--loc PATH`, `--dry-run`, `--no-validate`; `--server --dataset` only with `--dry-run`. | Local lock or HTTP preview. |
| `schema` | Classes, predicates, counts and RDFS/OWL declarations. | `--loc PATH` or `--data FILE`. | Local lock on `--loc` only. |
| `shacl` | `validate` data or `parse` shapes. | `--loc` or `--data FILE`, `--shapes FILE`. | Local lock on `--loc` only. |
| `shex` | `validate` data or `parse` schemas. | `--loc` or `--data FILE`, `--schema FILE`, `--shex-max-imports 64`, `--shex-max-import-mb 16`. | Local lock on `--loc` only. |
| `validation` | Manage write-time SHACL/ShEx guard. | `--loc`, `--lang shacl\|shex\|combined`, `--mode reject\|warn`, `--status`, `--off`. | Local lock. |
| `index` | Manage `text`, `geo` and `vector` indexes. | `--loc` (all; `vector embed` local-only) or `--server --dataset` (other `vector` ops). | Write lock or HTTP task. |
| `algo` | Run graph algorithms, export projections as Arrow files and manage named projections (`run`, `export`, `projections`). | `--loc PATH`; `export` takes `--out DIR`. | `projections list`/`get` read-only; others lock. |

`sparkles ontology --iri-mode` controls IRI validation for functional-style and OWL/XML
files (`strict` by default, reads `SPARKLES_IRI_MODE`); `--iri-mode=lenient` accepts
non-conformant IRIs common in legacy biomedical ontologies.

## Agents, models, and memory

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `mcp` | Serve MCP over stdio or bridge to `/$/mcp`. | `--loc [NAME=]PATH`, `--data FILE...`, or `--url URL` (`--token`). | Local lock on `--loc` only. |
| `ask` | Ground, draft, check, run and summarize SPARQL from questions. | `--loc` or `--data FILE...`, `DATASET`, `QUESTION` (`--questions FILE`). | Local lock on `--loc` only. |
| `ingest` | Convert Markdown, HTML and PDF to proposed facts on a review branch (`branch`) or an evidence batch (`claims`), or draft CSV/TSV mappings. | `--loc`, `DATASET`, `FILES...`, `--mode branch\|preview\|auto\|claims`. | Write lock. |
| `memory` | Import, sync, brief, recall, assert, query and review agent memory. | `--server --dataset` (`SPARKLES_MEMORY_DATASET`) or `--loc`; `sync --watch`. | HTTP or local lock. |
| `graphrag` | Build/refresh GraphRAG community reports and print status. | `--loc` or `--server --dataset`. | Write lock or HTTP. |
| `models` | Pull, list, verify or remove Hugging Face model snapshots. | `--dir` (`SPARKLES_MODELS_DIR`), `--manifest`, `--hub-token-file` (`HF_TOKEN`). | Model store dir; no DB lock. |

## Formatting, linting, editor, and file tools

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `fmt` | Format SPARQL, Turtle, TriG, NT, NQ, JSON-LD and SHACLC. | `--check`, `-l`, `--write`. | File-only; no lock. |
| `lint` | Lint SPARQL, Turtle and TriG. | `--fix` (safe fixes). | File-only; no lock. |
| `lsp` | Stdio language server (formatting, diagnostics, lint, fixes). | Reads `.sparklesfmt.toml` and optional `SPARKLES_TOKEN`. | No lock. |
| `openapi` | Print OpenAPI 3.1 spec offline. | `--format json\|yaml` (`json`). | No lock. |
| `completions` | Emit shell completions (`bash`, `zsh`, `fish`, `elvish`, `powershell`). | Shell name. | No lock. |
| `man` | Generate roff man pages. | Output directory. | No lock. |
| `convert` (`riot`) | Stream-convert, count or validate RDF files. | `--syntax`, `--output nq`, `--merge`, `--compress`, `--count`, `--validate`, `--check`. | File-only; no lock. |
| `compare` (`rdfdiff`, `rdfcompare`) | Test two RDF graphs or datasets for isomorphism. | Two input paths. | File-only; no lock. |
| `qparse`, `uparse` | Parse, print or inspect algebra and plan. | Query/update (`qparse --print plan` takes `--loc` or `--data`). | Lock only with `--loc`. |
| `iri`, `langtag`, `rset`, `rdfpatch` | Validate IRIs/tags, convert result sets or inspect RDF Patches. | Per-tool flags. | File-only; no lock. |
| `rsparql`, `rupdate` | Execute SPARQL against any SPARQL 1.1 HTTP endpoint. | `--service URL`, `--query` / `--update`. | Remote HTTP; no lock. |

## Exit codes

`0` indicates success (`ASK` exits `0` for both `true` and `false`). Nonzero codes
separate usage errors, negative findings, conflicts and failures.

| Command | Exit status | Meaning |
|---|---|---|
| Any CLI command | `2` | Unknown flag, missing argument or usage error. |
| `check` | `1`, `2` | `1` for errors or failed checks; `2` for warnings only. |
| `migrate` | `1` | Databases fall outside the migration window. |
| `shacl validate`, `shex validate`, `infer --check` | `1`, `2` | `1` for non-conforming data or findings; `2` for incomplete inference check. |
| `schema` | `2` | Exceeded configured budget. |
| `compare` | `1`, `2` | `1` when inputs differ; `2` on error. |
| `fmt --check`, `lint` | `1`, `2` | `1` for changes or findings; `2` on tool error. |
| `merge`, `revert`, `cherry-pick` | `2` | Branch conflicts prevented completion. |
| `merge` | `1` | A required gate suite refused the merge or its dry run. The verdict is on stdout. |
| `update`, `load`, `patch` and `infer` with `--dry-run` | `0`, `1` | `0` admitted/no-change; `1` refusal (stdout) or error (stderr). |
| Local `update`/`load` guard refusal | `3` | Validation guard rejected commit; findings on stderr. |
| Remote `update`, `load`, `patch` refusal | `1` | Server refused write; HTTP status on stderr. |
| `memory` | `3`, `75` | `3` partial; `75` server unreachable. |
| Backup and branch operations, `tasks show --watch` | `130` | Interrupted by signal. |

Prefer structured JSON output (`sparkles query --results json`,
`sparkles check --format json`) when status `1` is shared between negative results and
errors. Verify operational readiness, grants and isolated restores via
[startup and shutdown](../operations/README.md#startup-and-shutdown),
[access control](../server/README.md#graph-and-triple-protections) and
[test a restore](../operations/README.md#test-a-restore).
