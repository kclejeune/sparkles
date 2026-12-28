---
description: Command reference for the sparkles CLI, covering standalone local commands versus server commands, global options, progress bars, and exit codes.
---

# CLI reference

The `sparkles` binary runs both the HTTP server and every local or remote CLI tool for
loading, querying, validating, versioning, and administering RDF datasets. Full worked
examples live in [USAGE.md](../USAGE.md) and task guides live in
[CLI, formatting, and linting](../features/cli-and-formatting.md).

## Standalone local commands versus server commands

Sparkles operates in three distinct modes depending on how a command targets data. Local
persistent directories use exclusive file locking through `sparkles.lock`, so offline write
or query commands cannot open a dataset directory while `sparkles serve` holds it. Pass
`--server` and `--dataset` to operate against a live server over HTTP instead.

| Target mode | Flags and environment | Locking and process ownership |
|---|---|---|
| Standalone persistent store | `--loc PATH` (optional `--branch NAME`) | Acquires `sparkles.lock` on `PATH`; conflicts with a live server on the same directory. |
| Standalone in-memory files | `--data FILE...` (`query`, `schema`, `shacl`, `shex`, `mcp`, `ask`) | Builds a transient in-memory store; takes no directory lock. |
| Standalone file tools | Positional file paths (`fmt`, `lint`, `convert`, `compare`, `csv`, `iri`, `langtag`, `rset`, `rdfpatch`) | Operates directly on local files or stdin; opens no store. |
| Stopped catalog directory | `--data DIR` (`serve`, `migrate`, `secrets`), `--data-dir DIR` (`dataset`) | Locks the server catalog directory while `serve` is stopped. |
| Live HTTP server | `--server URL` (`SPARKLES_SERVER`), `--dataset NAME` | Connects over HTTP using `SPARKLES_TOKEN` or `sparkles auth login`; takes no local lock. |

Explicit local `--loc` or `--data` paths override `SPARKLES_SERVER`. Commands `load` and
`index vector` reject supplying both local and remote destinations. Local `update`, `load`,
and `patch` require an existing store unless `--create` is set.

Queries and updates accept one input source: inline text or `--file PATH` (`-` reads stdin
at most once per command). `load --format ttl -` reads Turtle from stdin and
`patch --format binary -` reads RDF Thrift; both accept `--receipt jsonl` locally and
remotely. Remote stdin uploads are single-use unless `--replay-stdin` stages the stream for
retries.

Credentials refuse plain non-loopback HTTP unless `--insecure-http` is passed, including
credentials embedded in `rsparql --service` and `rupdate --service` URLs. HTTPS connections
accept `--tls-profile`, `--tls-identity`, `--tls-pkcs11-module`, and `--tls-pkcs11-uri`.
Pass `--non-interactive` on any command to forbid prompts, editors, or interactive browser
logins.

## Global store and engine options

Global flags appear before or after the subcommand and apply only to commands that open a
store or run `serve`. File-only and purely remote commands (`auth`, `check`, `compare`,
`completions`, `config`, `convert`, `csv`, `fmt`, `iri`, `langtag`, `lint`, `lsp`, `man`,
`migrate`, `models`, `notify`, `openapi`, `ping`, `rdfpatch`, `replication`, `repo`,
`rset`, `rsparql`, `running`, `rupdate`, `secrets`, `source`, `tasks`, `uparse`, `version`)
ignore store flags. `log` accepts `--branch` while ignoring the other store flags.

| Flag | Default | Scope and behaviour |
|---|---|---|
| `--memory-profile default\|small` | `default` | Selects cache and query-memory defaults; explicit flags override. Auto-scales to host or cgroup memory. |
| `--cache-mb N` | `1024` (`small`: `256`) | Process-wide storage block cache in MiB. |
| `--result-cache-mb N` | `256` (`small`: `64`) | Query result cache in MiB (`0` disables). |
| `--derived-table-cache-mb N` | `256` (`small`: `64`) | Shared demand-reasoning derived table cache in MiB (`0` disables). |
| `--history-cache-mb N` | `512` (`small`: `128`) | Past-state cache in MiB for point-in-time (`--at`) reads. |
| `--vector-memory-mb N` | 25% RAM (max `4096`) | Per-generation packed vector and HNSW memory cap in MiB. |
| `--service-cache-mb N` | `64` (`small`: `16`) | `SERVICE <cache:...>` budget; `--service-cache-ttl` `3600` s, `--service-cache-disk-mb` `256` MiB, `--service-cache-mgmt`. |
| `--algo-threads N` | `0` (half cores) | Graph-algorithm pool threads; `--algo-max-threads-per-call` `4`, `--algo-cache-mb` `256`, `--algo-exact-betweenness-max` `100000`. |
| `--union-default-graph` | off | Treats the default graph as the union of all named graphs. |
| `--aggregate-errors MODE` | `jena` | Aggregate error reading: `jena`, `sparkles`, or `spec`. |
| `--branch NAME` | `main` | Target branch for `query`, `update`, `load`, `dump`, `log`, `diff`, `snapshot`, `compact`, `stats`, `clone`, `backup create`. |
| `--no-validate` | off | Skips write-time SHACL or ShEx validation on local `load`, `update`, and `infer`. |
| `--commit-digests` | off | Persists a change digest on every local commit (sticky once enabled on a database). |
| `--no-change-log` | off | Disables change-log recording unless dataset settings enable it (`--change-log-mb 1024`). |
| `--history-max-generations N` | `8` | Old index generations retained by named snapshots per dataset. |
| `--max-snapshots N` | `256` | Maximum named snapshots per dataset. |
| `--max-branches N` | `64` | Maximum branches per dataset including `main`; `--max-branch-depth` caps linked WAL segments before materializing. |
| `--max-prefixes N` | `10000` | Maximum stored namespace prefixes per dataset (`0` is unlimited). |
| `--no-patterns` | off | Skips predicate pattern tables in new generations (`--pattern-memory-mb` caps build memory up to `1024` MiB). |
| `--vocab-codec front\|fsst` | existing codec | Vocabulary compression codec for newly built generations. |
| `--geo-crs FILE` | built-in CRSs | Custom projected GeoSPARQL CRS JSON (`SPARKLES_GEO_CRS`). |
| `--log-format text\|json` | `text` | Diagnostic log format written to standard error. |
| `--non-interactive` | off | Refuses interactive prompts, editor launches, or browser sign-ins. |

## Server, datasets, and operations

| Command | Mode | Purpose | Key flags and defaults |
|---|---|---|---|
| `serve` | Local server | Run the HTTP server, web UI, and optional MCP or Bolt listeners. | `--data ./data`, `--host 127.0.0.1`, `--port 3030`, `--auth-config`, `--tls-cert`, `--tls-key`, `--read-only`. |
| `version` | Standalone | Print version, build identity, enabled features, allocator, and format versions. | `--verbose`, `--format text\|json`. |
| `ping` | Server HTTP | Check readiness via `GET /$/ready`. | `SERVER` (`127.0.0.1:3030`), `--path /$/ready`, `--timeout 4.0`, `--quiet`. |
| `dataset` | Stopped dir or HTTP | Manage datasets: `list`, `create`, `delete`, `rename`, `clone`. | `--data-dir DIR` (stopped catalog) or `--server URL`. |
| `settings` | HTTP or local file | Inspect, edit, apply, or check layered dataset and server settings. | `--server URL`, `--dataset NAME`, `--global`, `check`, `edit`, `set`. |
| `secrets` | HTTP or stopped dir | Manage runtime model keys (`list`, `set`, `unset`) or offline sealing (`rekey`, `unseal`). | `--server URL` (live) or `--data DIR --secrets-key --new-key` (stopped). |
| `auth` | Standalone or HTTP | Manage credentials: `hash`, `gen-token`, `grant`, `check`, `login`, `logout`, `status`, `token`. | `--server URL`, `--config FILE`; saves tokens in `$XDG_CONFIG_HOME/sparkles/credentials.toml`. |
| `check` | Standalone read-only | Verify storage files, indexes, and WAL without locking; safe beside `serve`. | `--loc PATH`, `--format text\|json`. |
| `migrate` | Stopped dir | Upgrade databases to current format versions (`--check` dry-runs read-only). | `--data DIR` or `--loc PATH`, `--check`. |
| `compact` | Standalone local | Merge delta updates into a new index generation. | `--loc PATH`, `--if-due`, `--partial auto\|off\|always`, `--branch NAME`. |
| `compaction` | Local or HTTP | Show or update automatic compaction thresholds. | `--loc PATH` or `--server URL --dataset NAME`. |
| `quota` | Local or HTTP | Inspect, set, or reset per-dataset storage quota. | `--loc PATH` or `--server URL --dataset NAME`, `--max-mb N`, `--default`. |
| `stats` | Standalone local | Print quad counts, generation metadata, predicate patterns, and disk usage. | `--loc PATH`, `--patterns`, `--branch NAME`. |
| `replication` | HTTP or local | Manage replication: `status`, `promote`, `demote`, `pause`, `resume`, `reseed`, `follow`. | `--server URL --dataset NAME`; offline `--loc PATH` supports `status` (read-only) and `promote`. |
| `notify` | Server HTTP | Inspect notification delivery status or send test events. | `--server URL`. |
| `running` | Server HTTP | List active queries with live phase, rows, time, and memory, or cancel one (`list`, `cancel`). | `--server URL`, `--dataset NAME`, `--format table\|json`, `--watch`, `--interval 2`, `--quiet`. |
| `tasks` | Server HTTP | List, follow, or cancel background server tasks (`list`, `show`, `cancel`). | `--server URL`, `--dataset NAME`, `--active`, `--format table\|json`, `--watch`, `--interval 2`, `--quiet`. |
| `config` | Standalone file | Convert or check Apache Jena Fuseki `config.ttl` and `shiro.ini` (`import fuseki`, `check fuseki`). | `PATH...`, `--out DIR`, `--check`, `--force`, `--shiro`, `--passwd`, `--format text\|json`. |

### Running queries and tasks monitoring

`running` and `tasks` default to their `list` subcommand, so `sparkles running --watch` and
`sparkles running list --watch` behave identically. Both display every query or task the
caller is authorized to inspect (all queries and tasks for `server-admin`). Query text is
never printed by `running`.

```sh
sparkles running --dataset wiki --watch
sparkles running cancel 0c2f6d1e
sparkles tasks --active
sparkles tasks show 7 --watch
sparkles tasks cancel 7
```

`running cancel ID` stops a query at its next resource check; pass `--registration KEY` or
`--principal NAME` when multiple registrations share one identifier. `tasks show ID --watch`
follows a task until completion and exits `1` if the task failed or was cancelled.
`--watch` polls every `--interval` seconds (`0.1` to `3600`), redrawing in place on a
terminal and printing line-delimited JSON under `--format json`. Pressing Ctrl-C exits with
status `130` while leaving the server task running.

## Data, queries, and updates

| Command | Mode | Purpose | Key flags and defaults |
|---|---|---|---|
| `load` | Local or HTTP | Bulk load RDF, CSV, or TSV files (`--create` initializes a new local store). | `--loc PATH` or `--server URL --dataset NAME`, `--graph`, `--base`, `--key`, `--no-validate`, `--dry-run`, `--quiet`. |
| `query` | Local, files, or HTTP | Execute SELECT, ASK, CONSTRUCT, or DESCRIBE. | `--loc`, `--data`, or `--server --dataset`; `--results text\|json\|csv\|tsv\|xml\|sparkles`, `--memory-mb`, `--at`, `--live`, `--progress`. |
| `update` | Local or HTTP | Execute SPARQL Update from a file or inline text. | `--loc` or `--server --dataset`, `--file`, `--dry-run`, `--message`. |
| `patch` | Local or HTTP | Apply RDF Patch files, one commit per file. | `--loc` or `--server --dataset`, `--dry-run`, `--format text\|binary`. |
| `dump` | Local or HTTP | Export a dataset or graph in any RDF syntax. | `--loc` or `--server --dataset`, `--format nq`, `--compress`, `--at`. |
| `export` | Standalone local | Write a portable `.spkx` archive of a dataset at a single commit. | `--loc PATH`, `--out FILE`, `--at`, `--branch NAME`. |
| `queries` | Local or HTTP | Manage stored parameterized SPARQL queries (`list`, `get`, `versions`, `put`, `delete`, `run`). | `--loc` or `--server --dataset`. |
| `views` | Local or HTTP | Manage incremental materialized views and output graphs (`list`, `get`, `put`, `delete`, `rebuild`). | `--loc` or `--server --dataset`, `--as-graph`, `--graph`, `--declassify`, `--drop-graph`. |
| `analysis` | Local or HTTP | Manage maintained analyses (`define`, `run`, `status`, `results`, `reconcile`). | `--loc` or `--server --dataset`, `--graph`, `--predicate`, `--plan FILE`, `--wait SECONDS`, `--format text\|json`. |
| `graphql` | Standalone local | Run GraphQL queries or manage mapping schemas (`run`, `schema`). | `--loc PATH`. |
| `cypher` | Local or HTTP | Run a read-only openCypher query or print its translated SPARQL. | `--loc` or `--server --dataset`, `--file`, `--param NAME=JSON`, `--results`, `--sparql`, `--at`. |
| `describe-settings` | Local or HTTP | Show or set DESCRIBE mode (`cbd`, `scbd`, `outgoing`). | `--loc` or `--server --dataset`. |
| `source` | Server HTTP | Browse, register, and load checksum-pinned catalog sources. | `--server URL`, `--dataset NAME`. |
| `csv` | Standalone file | Convert CSV or TSV tables to RDF (`convert`) or emit CSVW metadata (`mapping`). | Input file(s), `--base`, `--key`, `--format nt\|nq\|ttl`. |
| `map` | File, local, or HTTP | Run, validate, convert, or draft R2RML, RML, and YARRRML mappings. | Mapping file; `--loc` or `--server --dataset` for stored mappings. |

### Progress output on standard error

Local `load` and other long-running commands draw progress on standard error while keeping
standard output clean for data or JSON receipts. On a terminal at least 50 columns wide and
6 lines tall, multi-file loads display up to eight active file bars above the overall bar.
When standard error is piped or redirected, `load` prints periodic text updates every two
seconds or 5% of progress. Pass `-q` or `--quiet` to suppress progress bars and phase logs
while keeping warnings, errors, and final summaries.

| Commands | Progress indicator |
|---|---|
| `load` (local) | Phase, quad count, percentage, per-file bars, and ETA when input size is known. |
| `backup`, `restore`, `restore-server`, `restore-protected`, `verify`, `policy run`, `repo verify`, `gc`, `copy` | Bytes transferred, new versus reused blobs, or server task progress with `--server`. |
| `dump` | Quads written locally, or bytes received over `--server` (omitted when dumping to a terminal). |
| `compact`, `snapshot rebase`, `clone`, `dataset clone` | Quads processed, rows written, or files copied (`dataset clone --server` follows the server task). |
| `index text`, `index geo`, `index vector` | Sub-index build progress (`index geo status` also reports in-memory spatial index loading). |
| `infer`, `reason`, `ontology classify`, `ontology check`, `algo run`, `views put`, `views rebuild` | Current execution phase; `algo run --write-graph` counts write-back batches. |

## Versioning, history, and backups

| Command | Mode | Purpose | Key flags and defaults |
|---|---|---|---|
| `branch` | Local or HTTP | Manage branches and merge gates (`list`, `create`, `show`, `delete`, `protect`, `gate get\|set\|runs`). | `--loc` or `--server --dataset`. |
| `merge` | Local or HTTP | Three-way merge a source branch into `--into` (`main`), enforcing branch gates. | `--loc` or `--server --dataset`, source branch, `--gate-override-*`. |
| `revert` | Local or HTTP | Undo an earlier commit with a new commit on `--branch`. | `--loc` or `--server --dataset`, commit selector. |
| `cherry-pick` | Local or HTTP | Apply one commit from another branch onto `--branch`. | `--loc` or `--server --dataset`, commit selector. |
| `snapshot` | Standalone local | Manage named snapshots and history retention (`list`, `create`, `delete`, `history`, `retain`, `schedule`, `gc`, `catalog`, `rebase`). | `--loc PATH`, `--branch NAME`. |
| `log` | Standalone read-only | List commit metadata safely beside a running server. | `--loc PATH`, `--branch`, `--limit 20`, `--at`, `--format text\|json`. |
| `diff` | Standalone local | Compute quads added and removed between revisions (`N`, `commit:N`, `time:...`, `snapshot:NAME`, `head`). | `--loc PATH`, `FROM [TO]`, `--branch`, `--format diff\|json\|count\|patch\|patch-binary`. |
| `history` | Standalone local | Query the recorded change log across a commit range. | `--loc PATH`, `--from`, `--to`, `--op add\|remove`, `--limit 100`. |
| `clone` | Standalone local | Copy a database with a fresh dataset identity. | `--loc`, `--to DIR`, `--branch`, `--mode auto\|link\|rebuild`, `--inferences copy\|drop`, `--jobs copy\|drop`. |
| `git` | Standalone local | Canonical Git tree serialization (`export`, `import`, `write-tree`, `verify`). | `--loc PATH` (or `--dir PATH` read-only for `verify`). |
| `backup` | Local or HTTP | Write N-Quads dumps (`--loc --out`) or manage repository backups (`create`, `list`, `show`, `restore`, `verify`, `delete`, `policy`). | `--backup-config FILE` (`SPARKLES_BACKUP_CONFIG`), `--compress zstd`. |
| `repo` | Standalone repo | Administer backup repositories (`add`, `key`, `list`, `show`, `test`, `verify`, `remove`, `gc`, `locks`). | `--backup-config FILE` (`SPARKLES_BACKUP_CONFIG`). |

## Ontologies, reasoning, validation, search, and AI

| Command | Mode | Purpose | Key flags and defaults |
|---|---|---|---|
| `reason` | Local, files, or HTTP | Unified reasoning entrypoint: materialize, classify, query, explain, diagnose, diff, or clear inferences. | `--profile`, `--loc`, `--server --dataset`, or input files. |
| `ontology` | Local, files, or HTTP | OWL 2 summaries, axioms, profiles, edits, modules, and classification. | `--loc`, `--server --dataset`, or file; `--graph`, `--no-imports`, `--mode lenient\|strict`, `--iri-mode strict\|lenient`. |
| `infer` | Local (preview HTTP) | Materialize (`rdfs`, `rdfs-simple`, `owl-rl`, Jena rules), export, status, or `--check`. | `--loc PATH`, `--dry-run`, `--no-validate`; `--server --dataset` applies only with `--dry-run`. |
| `schema` | Local or files | Inspect classes, predicates, exact counts, and RDFS or OWL declarations. | `--loc PATH` or `--data FILE`. |
| `shacl` | Local or files | Validate graphs against SHACL shapes (`validate`) or parse and convert shapes (`parse`). | `--loc` or `--data FILE`, `--shapes FILE`. |
| `shex` | Local or files | Validate graphs against ShEx 2.2 schemas (`validate`) or parse schemas (`parse`). | `--loc` or `--data FILE`, `--schema FILE`, `--shex-max-imports 64`, `--shex-max-import-mb 16`. |
| `validation` | Standalone local | Configure write-time SHACL or ShEx guards. | `--loc`, `--lang shacl\|shex\|combined`, `--mode reject\|warn`, `--status`, `--off`. |
| `index` | Local or HTTP | Manage `text`, `geo`, and `vector` indexes (`vector embed` is local-only). | `--loc` (all index types) or `--server --dataset` (remote vector management). |
| `algo` | Standalone local | Run CSR graph algorithms, export Arrow projections, and manage named projections (`run`, `export`, `projections`). | `--loc PATH`, `--out DIR`, `--write-graph`. |
| `mcp` | Local, files, or HTTP | Serve MCP over stdio against local datasets or bridge to a remote `/$/mcp`. | `--loc [NAME=]PATH`, `--data FILE...`, or `--url URL` (`--token`). |
| `ask` | Local or files | Ground, draft, verify, run, and summarize SPARQL from natural-language questions. | `--loc` or `--data FILE...`, `DATASET`, `QUESTION` (`--questions FILE`). |
| `ingest` | Standalone local | Convert Markdown, HTML, and PDF to proposed facts (`branch`, `claims`, `preview`, `auto`) or draft CSV mappings. | `--loc`, `DATASET`, `FILES...`, `--mode branch\|preview\|auto\|claims`. |
| `memory` | HTTP or local | Import, sync, brief, recall, assert, query, and review cited agent memory. | `--server --dataset` (`SPARKLES_MEMORY_DATASET`) or `--loc`; `sync --watch`. |
| `graphrag` | Local or HTTP | Build or refresh hierarchical GraphRAG community reports and print status. | `--loc` or `--server --dataset`. |
| `models` | Local model store | Pull, list, verify, or remove pinned Hugging Face model snapshots. | `--dir` (`SPARKLES_MODELS_DIR`), `--manifest`, `--hub-token-file` (`HF_TOKEN`). |

## Formatting, linting, editor, and file tools

| Command | Mode | Purpose | Key flags and defaults |
|---|---|---|---|
| `fmt` | Standalone file | Format SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACLC. | `--check`, `-l`, `--write`, `--sort`, `--canonicalize`. |
| `lint` | Standalone file | Lint SPARQL, Turtle, and TriG files with optional safe auto-fixes. | `--fix`, `--strict`, `--max-bytes`. |
| `lsp` | Standalone stdio | Language server providing formatting, diagnostics, lints, and quick fixes. | Reads `.sparklesfmt.toml` and optional `SPARKLES_TOKEN`. |
| `openapi` | Standalone | Print the OpenAPI 3.1 HTTP specification offline without starting a server. | `--format json\|yaml` (`json`). |
| `completions` | Standalone | Emit shell completions for `bash`, `zsh`, `fish`, `elvish`, or `powershell`. | Shell name. |
| `man` | Standalone | Generate roff man pages for `sparkles` and every subcommand. | Output directory. |
| `convert` (`riot`) | Standalone file | Stream-convert, count, or validate RDF files across syntaxes. | `--syntax`, `--output nq`, `--merge`, `--compress`, `--count`, `--validate`, `--check`. |
| `compare` (`rdfdiff`, `rdfcompare`) | Standalone file | Test two RDF graphs or datasets for isomorphism. | Two input file paths. |
| `qparse`, `uparse` | File (plan: local) | Parse, pretty-print, or inspect SPARQL algebra and physical plans. | Query or update input (`qparse --print plan` takes `--loc` or `--data`). |
| `iri`, `langtag`, `rset`, `rdfpatch` | Standalone file | Validate IRIs or BCP 47 language tags, convert result sets, or inspect RDF Patches. | Per-tool flags. |
| `rsparql`, `rupdate` | Remote HTTP | Execute SPARQL queries or updates against any SPARQL 1.1 HTTP endpoint. | `--service URL`, `--query` or `--update`. |

## Exit codes

Exit status `0` indicates success (`ASK` queries exit `0` for both `true` and `false`).
Nonzero codes separate argument errors, validation findings, branch conflicts, and runtime
failures. Use structured JSON output (`sparkles query --results json`,
`sparkles check --format json`) when scripts must distinguish negative findings from runtime
errors that share exit status `1`.

| Command | Exit status | Meaning |
|---|---|---|
| Any command | `2` | Unknown flag, missing argument, or CLI usage error. |
| `check` | `1`, `2` | `1` for storage errors or failed checks; `2` for warnings only. |
| `migrate` | `1` | One or more databases fall outside the supported format migration window. |
| `shacl validate`, `shex validate`, `infer --check` | `1`, `2` | `1` for non-conforming data or inconsistency findings; `2` for incomplete inference check. |
| `schema` | `2` | Configured entry or memory budget exceeded. |
| `compare` | `1`, `2` | `1` when input graphs or datasets differ; `2` on parse or I/O error. |
| `fmt --check`, `lint` | `1`, `2` | `1` when formatting changes or lint findings remain; `2` on tool error. |
| `merge`, `revert`, `cherry-pick` | `2` | Three-way branch conflicts prevented completion. |
| `merge` | `1` | A required merge gate suite refused the merge or dry run; verdict written to stdout. |
| `update`, `load`, `patch`, `infer` with `--dry-run` | `0`, `1` | `0` when admitted or no-op; `1` on refusal (stdout) or runtime error (stderr). |
| Local `update` or `load` guard refusal | `3` | Write-time SHACL or ShEx guard rejected the commit; findings written to stderr. |
| Remote `update`, `load`, `patch` refusal | `1` | Server refused the write; HTTP status details written to stderr. |
| `memory` | `3`, `75` | `3` for partial completion; `75` when the remote server is unreachable. |
| Backup, branch, `running --watch`, `tasks show --watch` | `130` | Interrupted by SIGINT (Ctrl-C). |
