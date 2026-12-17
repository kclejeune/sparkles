---
description: Command reference for the sparkles CLI, covering subcommands by domain, global store options, targeting rules, and exit codes.
---

# CLI reference

The `sparkles` binary provides both the HTTP server and the command-line tools for
loading, querying, validating, versioning, and administering RDF databases. Commands that
open a database directory acquire its `sparkles.lock` file and cannot run concurrently
with a live server on the same directory. Use remote targeting (`--server` and
`--dataset`) when a server owns the database, or inspect read-only metadata with commands
marked safe alongside a running server.

For complete flag descriptions, worked workflows, and subcommand examples, see the
[complete CLI and usage manual](../USAGE.md) and the
[environment variables reference](../ENVIRONMENT.md).

## Target selection and ownership

An explicit local path selects the database even when the environment names a
remote server or dataset. Commands such as `load` and `index vector` reject a
second destination supplied on the command line. With `memory` and `graphrag`,
`--dataset` can give a local database a label. Local writes with `update`,
`load` or `patch` require an existing database unless `--create` is explicit.

A query or update accepts one source. Pass inline text or use `--file PATH`.
The value `--file -` reads standard input, including for `memory query` and
`memory assert`. Only one input per invocation can read stdin. Local write
receipts identify the database and branch. Memory assertion and import receipts
include `target` and `branch` in JSON output.

`load --format ttl -` reads Turtle from stdin. `patch --format binary -` reads
RDF Thrift. Both support `--receipt jsonl` locally and remotely. Remote stdin
is single-use unless `--replay-stdin` allows the SDK to stage it and retry
a verified refusal. [Loading RDF](../USAGE.md#load-and-query-rdf) describes
compression, `--max-stage-bytes` and transaction boundaries.

| Target mode | Flags and environment | Ownership and locking |
|---|---|---|
| Local persistent store | `--loc PATH` (and optional `--branch NAME`) | Opens `PATH` directly and holds `sparkles.lock` for the duration of the command, except metadata-only read commands that bypass the writer lock. |
| Local in-memory files | `--data FILE...` (on `query`, `schema`, `shacl`, `shex`) | Reads input files into a transient in-memory store with no directory lock. |
| Remote server | `--server URL` (or `SPARKLES_SERVER`) and `--dataset NAME` | Sends HTTP requests to a running server. Uses `SPARKLES_TOKEN` or saved credentials from `sparkles auth login`. |
| Catalog directory | `--data DIR` (on `serve`, `migrate`, `secrets`) or `--data-dir DIR` (on `dataset`) | Targets a server data directory holding the dataset registry and persistent stores. |

Commands refuse to send bearer tokens or basic credentials over plain HTTP to a
non-loopback host unless `--insecure-http` is passed.

## Global options

Global flags may appear before or after the subcommand name. Store and engine options
apply only to commands that open a database or run `serve`. Commands that open no store,
such as `auth`, `check`, `fmt`, `lint`, `lsp`, `openapi`, `ping`, and the standalone file
tools, hide and ignore these options.

| Flag | Default | Scope and behaviour |
|---|---|---|
| `--memory-profile default\|small` | `default` | Selects cache and query-memory defaults. Explicit cache flags override the profile. |
| `--cache-mb N` | `1024` (`small`: `256`) | Process-wide block cache size in MiB. Scales down on constrained hosts. |
| `--result-cache-mb N` | `256` (`small`: `64`) | Process-wide query result cache in MiB. `0` disables caching. |
| `--derived-table-cache-mb N` | `256` (`small`: `64`) | Process-wide retained table budget for demand reasoning in MiB. |
| `--history-cache-mb N` | `512` (`small`: `128`) | Memory in MiB for materialized past states during point-in-time reads. |
| `--vector-memory-mb N` | `4096` | Memory limit in MiB per index generation for packed vectors and HNSW graphs. |
| `--service-cache-mb N` | `64` (`small`: `16`) | Memory budget in MiB for `SERVICE <cache:...>` results. `--service-cache-ttl` defaults to `3600` s and `--service-cache-disk-mb` to `256` MiB. |
| `--algo-threads N` | `0` (half of cores) | Shared thread pool for graph algorithms. `--algo-max-threads-per-call` defaults to `4` and `--algo-cache-mb` to `256`. |
| `--union-default-graph` | off | Treats the default graph as the union of all named graphs. |
| `--aggregate-errors MODE` | `jena` | Controls aggregate error semantics (`jena`, `sparkles`, or `spec`). |
| `--branch NAME` | `main` | Selects the target branch for `query`, `update`, `load`, `dump`, `log`, `diff`, `snapshot`, `compact`, `stats`, `clone`, and `backup create`. |
| `--no-validate` | off | Skips write-time validation on local `load`, `update`, and `infer`. |
| `--commit-digests` | off | Persists a change digest on every commit for opened local databases. |
| `--no-change-log` | off | Disables recording the history change log unless dataset settings enable it. `--change-log-mb` defaults to `1024`. |
| `--vocab-codec front\|fsst` | existing codec | Sets the vocabulary codec for newly built index generations. |
| `--geo-crs FILE` | built-in CRSs | Loads custom projected GeoSPARQL CRS definitions from JSON. Also reads `SPARKLES_GEO_CRS`. |
| `--log-format text\|json` | `text` | Formats diagnostic log output written to standard error. |

For storage-engine tuning flags such as `--max-snapshots`, `--max-branches`,
`--max-prefixes`, `--no-patterns`, `--wal-prealloc-kb`, and `--no-group-commit`, see
[serve options](../USAGE.md#serve-options).

## Server, datasets, and operations

These subcommands run the HTTP server, administer datasets and settings, and maintain
on-disk storage integrity and upgrades.

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `serve` | Run the Fuseki-compatible SPARQL server and web UI. | `--data DIR`, `--host 127.0.0.1`, `--port 3030`, `--auth-config FILE`, `--tls-cert FILE`, `--tls-key FILE`, `--read-only`. | Holds `sparkles.lock` on every opened persistent dataset in `--data`. |
| `ping` | Check server readiness via `GET /$/ready`. | Positional `SERVER` (default `127.0.0.1:3030`), `--path /$/ready`, `--timeout 4.0`, `--quiet`. | Remote HTTP only; no local lock. |
| `dataset` | Create, list, rename, clone, or remove datasets (`list`, `create`, `delete`, `rename`, `clone`). | `--data-dir DIR` (stopped server) or `--server URL`. | Locks catalog when using `--data-dir`; remote HTTP otherwise. |
| `settings` | Inspect, edit, apply, or validate layered dataset and server settings. | `--server URL`, `--dataset NAME`, `--global`, `check`, `edit`, `set`. | Remote HTTP for live edits; read-only local files for `check`. |
| `secrets` | Manage sealed runtime model API keys on a server or rekey a stopped store. | `--server URL` (`list`, `set`, `unset`), or `--data DIR` (`rekey`, `unseal`, `--secrets-key`, `--new-key`). | Remote HTTP for runtime keys; stopped server for `rekey` and `unseal`. |
| `auth` | Hash passwords, mint tokens, verify auth files, and sign in for CLI sessions (`hash`, `gen-token`, `grant`, `check`, `login`, `logout`, `status`, `token`). | `--server URL`, `--config FILE`. | No database lock. Writes `$XDG_CONFIG_HOME/sparkles/credentials.toml` on `login`. |
| `check` | Verify database files, indexes, and write-ahead logs without modifying them. | `--loc PATH`, `--format text\|json`. | Read-only; safe alongside a running server. |
| `migrate` | Upgrade a stopped server's databases or one store to the current on-disk format versions. | `--data DIR` or `--loc PATH`, `--check` (dry-run version report). | Requires exclusive access on a stopped database; `--check` is read-only. |
| `compact` | Merge overlay updates into a fresh compressed index generation. | `--loc PATH`, `--if-due`, `--partial auto\|off\|always`, `--branch NAME`. | Exclusive local lock on `--loc`. |
| `compaction` | Show or update automatic compaction thresholds for a dataset. | `--loc PATH` or `--server URL --dataset NAME`. | Local lock on `--loc`; remote HTTP otherwise. |
| `quota` | Inspect, set, or reset a persistent dataset's storage quota. | `--loc PATH` or `--server URL --dataset NAME`, `--max-mb N`, `--default`. | Local lock on `--loc`; remote HTTP otherwise. |
| `stats` | Print dataset quad counts, generation metadata, and disk usage. | `--loc PATH`, `--patterns`, `--branch NAME`. | Local lock on `--loc`. |
| `vocab-index` | Add the numeric column (`vocab.num`) to an existing generation built without it. | `--loc PATH`. | Exclusive local lock. |
| `replication` | Manage dataset replication (`status`, `promote`, `demote`, `pause`, `resume`, `reseed`, `follow`). | `--server URL --dataset NAME` (and offline `--loc PATH` for `status` and `promote`). | Remote HTTP; `status --loc` inspects metadata directly without acquiring the writer lock, while `promote --loc` acquires the local lock. |
| `notify` | Inspect outbound notification delivery status or send a test event. | `--server URL`. | Remote HTTP only. |
| `config` | Convert or check external server configurations such as Fuseki `config.ttl` and `shiro.ini` (`import fuseki`, `check fuseki`). | Input `PATH...`, `--out DIR`, `--check`, `--force`, `--shiro FILE`, `--passwd FILE`, `--format text\|json`. | Read-only on config files; no database lock. |

## Data, queries, and updates

These commands load, export, query, and mutate RDF datasets, tabular inputs, and stored
mappings.

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `load` | Bulk load RDF, CSV, or TSV files into a database (use `--create` to initialize a missing local store). | `--loc PATH` or `--server URL --dataset NAME`, `--graph IRI`, `--base IRI`, `--key COLUMN`, `--no-validate`. | Exclusive local write lock on `--loc`; HTTP upload on `--server`. |
| `query` | Execute a SPARQL SELECT, ASK, CONSTRUCT, or DESCRIBE query. | `--loc PATH`, `--data FILE`, or `--server URL --dataset NAME`; `--results text\|json\|csv\|tsv\|xml\|sparkles`, `--memory-mb N`, `--at REV`, `--live`. | Local lock on `--loc`; no lock on `--data` or `--server`. |
| `update` | Execute a SPARQL Update script or inline statement. | `--loc PATH` or `--server URL --dataset NAME`, `--file PATH`, `--dry-run`, `--message TEXT`. | Local write lock on `--loc`; HTTP update on `--server`. |
| `patch` | Apply RDF Patch files, one commit per file. | `--loc PATH` or `--server URL --dataset NAME`. | Local write lock on `--loc`; HTTP patch on `--server`. |
| `dump` | Export a database or named graph in any supported RDF syntax. | `--loc PATH` or `--server URL --dataset NAME`, `--format nq` (default), `--compress`, `--at REV`. | Local lock on `--loc`; remote HTTP on `--server`. |
| `queries` | Manage and execute stored parameterized SPARQL queries (`list`, `get`, `versions`, `put`, `delete`, `run`). | `--loc PATH`. | `list`, `get`, and `versions` read without acquiring the database writer lock; `put`, `delete`, and `run` acquire the local lock. |
| `views` | Create, list, inspect, or remove incremental materialized views. | `--loc PATH` or `--server URL --dataset NAME`. | Local lock on `--loc`; remote HTTP on `--server`. |
| `graphql` | Execute GraphQL queries or manage the dataset's GraphQL mapping schema (`run`, `schema`). | `--loc PATH`. | `schema get` and `schema versions` inspect metadata directly without acquiring the database writer lock; other subcommands acquire the local lock. |
| `describe-settings` | Show or change DESCRIBE expansion mode (`cbd`, `scbd`, `outgoing`) and limits. | `--loc PATH` or `--server URL --dataset NAME`. | Local lock on `--loc`; remote HTTP on `--server`. |
| `source` | Browse, register, and load checksum-pinned catalog sources on a server. | `--server URL`, `--dataset NAME`. | Remote HTTP only. |
| `csv` | Convert CSV or TSV tables to RDF without loading (`convert`), or emit CSVW metadata (`mapping`). | Input file(s), `--base IRI`, `--key COLUMN`, `--format nt\|nq\|ttl`. | Read-only on input files; no database lock. |
| `map` | Run, validate, convert, or draft R2RML, RML, and YARRRML mappings. | Mapping file, `--loc PATH` or `--server URL --dataset NAME` for stored mappings. | No lock for standalone file runs; locks `--loc` for stored mappings. |

## Versioning, history, and backups

Sparkles tracks every write as a commit and supports branches, named snapshots, Git
export, and incremental backup repositories.

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `branch` | Manage branches (`list`, `create`, `show`, `delete`, `protect`). | `--loc PATH` or `--server URL --dataset NAME`. | Local lock on `--loc`; remote HTTP on `--server`. |
| `merge` | Merge a source branch into `--branch` (`main` by default). | `--loc PATH` or `--server URL --dataset NAME`, source branch name. | Local write lock on `--loc`; remote HTTP on `--server`. |
| `revert` | Undo an earlier commit on `--branch` with a new commit. | `--loc PATH` or `--server URL --dataset NAME`, commit selector. | Local write lock on `--loc`; remote HTTP on `--server`. |
| `cherry-pick` | Apply one commit from another branch onto `--branch`. | `--loc PATH` or `--server URL --dataset NAME`, commit selector. | Local write lock on `--loc`; remote HTTP on `--server`. |
| `snapshot` | Pin commits with named snapshots and manage history retention (`list`, `create`, `delete`, `history`, `retain`, `schedule`, `gc`, `catalog`). | `--loc PATH`, `--branch NAME`. | Local lock on `--loc`. |
| `log` | List commit metadata for a database or branch. | `--loc PATH`, `--branch NAME`, `--limit 20`, `--at REV`, `--format text\|json`. | Read-only on `--loc`; safe alongside a running server. |
| `diff` | Print quads added and removed between two revisions (`N`, `commit:N`, `time:...`, `snapshot:NAME`, `head`). | `--loc PATH`, `FROM [TO]`, `--branch NAME`, `--format diff\|json\|count\|patch\|patch-binary`. | Local lock on `--loc`. |
| `history` | Query recorded changes across a commit range from the change log. | `--loc PATH`, `--from REV`, `--to REV`, `--op add\|remove`, `--limit 100`. | Local lock on `--loc`. |
| `clone` | Copy a database into a new independent store with a fresh dataset identity. | `--loc PATH`, `--to DIR`, `--branch NAME`, `--mode auto\|link\|rebuild`, `--inferences copy\|drop`. | Local lock on source `--loc`. |
| `git` | Export branches to canonical Git commits, import Git refs, write snapshot trees, or verify trees (`export`, `import`, `write-tree`, `verify`). | `--loc PATH` (or `--dir PATH` for `verify`). | Local lock on `--loc`; read-only on `verify`. |
| `backup` | Capture compressed N-Quads dumps (`--loc --out`) or manage repository backups (`create`, `list`, `show`, `restore`, `verify`, `delete`). | `--backup-config FILE` (or `SPARKLES_BACKUP_CONFIG`), `--compress zstd` (default for file dumps). | Local lock on `--loc`; repository lock on shared backup repos. |
| `repo` | Administer backup repositories (`add`, `key`, `list`, `show`, `test`, `verify`, `remove`, `gc`, `locks`). | `--backup-config FILE` (or `SPARKLES_BACKUP_CONFIG`). | Repository lock for mutating ops; no database lock. |

## Ontologies, reasoning, validation, and search

These commands inspect schemas, classify OWL 2 ontologies, materialize inferences, check
SHACL and ShEx constraints, and build search or graph-analytics indexes.

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| [`reason`](../reasoning/README.md#reasoning-from-the-command-line) | Materialize rules, classify OWL ontologies, query, explain, check diagnostics, compare entailments or clear inferences. | `--profile`, `--loc PATH`, `--server URL --dataset NAME`, ontology file or query data files, depending on the subcommand. | The underlying `infer`, `ontology` or `query` command determines the lock and exit status. |
| `ontology` | Inspect OWL 2 summaries, axioms, profiles, edits, and classifications on a store or ontology file. | `--loc PATH`, `--server URL --dataset NAME`, or file path; `--graph`, `--no-imports`, `--mode lenient\|strict` (`lenient`), `--iri-mode strict\|lenient` (`strict`, env `SPARKLES_IRI_MODE`). | Local lock on `--loc`; read-only on ontology files; remote HTTP on `--server`. |
| `infer` | Materialize inferences (`rdfs`, `rdfs-simple`, `owl-rl`, or Jena rules), export derived triples, inspect status, or run consistency checks (`--check`). | `--loc PATH`, `--no-validate`. | Local lock on `--loc`. |
| `schema` | Print classes, predicates, exact counts, and RDFS/OWL declarations. | `--loc PATH` or `--data FILE`. | Local lock on `--loc`; no lock on `--data`. |
| `shacl` | Validate data against SHACL shapes or parse and convert shapes between syntaxes (`validate`, `parse`). | `--loc PATH` or `--data FILE`, `--shapes FILE`. | Local lock on `--loc`; no lock on `--data` or `parse`. |
| `shex` | Validate data against ShEx schemas and shape maps or parse and print schemas (`validate`, `parse`). | `--loc PATH` or `--data FILE`, `--schema FILE`, `--shex-max-imports 64`, `--shex-max-import-mb 16`. | Local lock on `--loc`; no lock on `--data` or `parse`. |
| `validation` | Inspect, configure, or disable the dataset write-time SHACL or ShEx guard. | `--loc PATH`, `--lang shacl\|shex\|combined`, `--mode reject\|warn`, `--status`, `--off`. | Local lock on `--loc`. |
| `index` | Manage full-text (`text`), spatial (`geo`), and vector (`vector`) indexes. | `--loc PATH` (`text`, `geo`, and all `vector` subcommands, including local-only `vector embed`) or `--server URL --dataset NAME` (other `vector` subcommands). | Local write lock on `--loc`; background task on `--server` for remote `vector` subcommands. |
| `algo` | Run graph algorithms (PageRank, communities, similarity, embeddings) and manage named projections (`run`, `projections`). | `--loc PATH`. | `projections list` and `projections get` inspect metadata directly without acquiring the database writer lock; other subcommands acquire the local lock. |

The `--iri-mode` option on `sparkles ontology` controls IRI validation when reading
functional-style and OWL/XML ontology files. It defaults to `strict` and reads
`SPARKLES_IRI_MODE` when the flag is omitted. Passing `--iri-mode=lenient` accepts
non-conformant IRIs commonly found in legacy biomedical ontologies while keeping strict
validation as the default.

## Agents, models, and memory

These commands expose Sparkles over MCP, run natural-language queries, ingest documents,
and synchronize coding-assistant memory.

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `mcp` | Serve databases or RDF files over the Model Context Protocol (JSON-RPC on stdin/stdout), or bridge stdio to a running server's `/$/mcp`. | `--loc [NAME=]PATH`, `--data FILE...`, or `--url URL` (with optional `--token TOKEN`). | Local lock on `--loc`; no lock on `--data` or `--url`. |
| `ask` | Answer natural-language questions by grounding, drafting, checking, running, and summarizing SPARQL. | `--loc PATH` or `--data FILE...`, `DATASET`, `QUESTION` (or `--questions FILE`). | Local lock on `--loc`; no lock on `--data`. |
| `ingest` | Convert Markdown, HTML, and PDF documents into proposed facts on a review branch, or draft CSV/TSV mappings. | `--loc PATH`, `DATASET`, `FILES...`, `--mode branch\|preview\|auto\|claims`. | Local write lock on `--loc`. |
| `memory` | Import, sync, brief, recall, assert, query, and review coding-agent memory. | `--server URL --dataset NAME` (or `SPARKLES_MEMORY_DATASET`), or offline `--loc PATH`, `sync --watch`. | Remote HTTP against the configured memory server; local lock on offline `--loc`. |
| `graphrag` | Build or refresh GraphRAG community reports and print report status or titles. | `--loc PATH` or `--server URL --dataset NAME`. | Local write lock on `--loc`; remote HTTP on `--server`. |
| `models` | Pull, list, verify, or remove pinned local model snapshots from Hugging Face Hub. | `--dir DIR` (or `SPARKLES_MODELS_DIR`), `--manifest FILE`, `--hub-token-file FILE` (or `HF_TOKEN`). | Writes to the local model store directory; no database lock. |

## Formatting, linting, editor, and file tools

These standalone tools format, lint, inspect, convert, and compare RDF and SPARQL files
or generate API and shell artifacts without opening a database directory.

| Command | Purpose | Key flags and defaults | Lock / ownership |
|---|---|---|---|
| `fmt` | Format SPARQL, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACLC. | `--check`, `-l` (list changed files), `--write`. | File-only; no database lock. |
| `lint` | Lint SPARQL, Turtle, and TriG for scope, prefix, variable, join, and literal issues. | `--fix` (applies safe fixes). | File-only; no database lock. |
| `lsp` | Run the stdio language server for formatting, diagnostics, lint findings, and quick fixes. | Reads `.sparklesfmt.toml` and optional `SPARKLES_TOKEN`. | No database lock. |
| `openapi` | Print the OpenAPI 3.1 HTTP API specification without starting a server. | `--format json\|yaml` (`json`). | No database lock. |
| `completions` | Emit shell completion scripts for `bash`, `zsh`, `fish`, `elvish`, or `powershell`. | Shell name argument. | No database lock. |
| `man` | Generate roff man pages for `sparkles` and every subcommand. | Output directory argument. | No database lock. |
| `convert` (`riot`) | Stream-convert, count, or validate RDF files across supported syntaxes. | `--syntax`, `--output nq` (default), `--merge`, `--compress`, `--count`, `--validate`, `--check`. | File-only; no database lock. |
| `compare` (`rdfdiff`, `rdfcompare`) | Compare two RDF graphs or datasets for isomorphism. | Two input paths. | File-only; no database lock. |
| `qparse`, `uparse` | Parse, print, or inspect the algebra and physical plan of SPARQL queries or updates. | Query or update file/text (`qparse --print plan` reads store flags and accepts `--loc PATH` or `--data FILE`). | No database lock, except `qparse --print plan --loc` which opens the database under its writer lock. |
| `iri`, `langtag`, `rset`, `rdfpatch` | Validate IRIs and BCP 47 language tags, convert SPARQL result sets, or inspect RDF Patches. | Format and input flags per tool. | File-only; no database lock. |
| `rsparql`, `rupdate` | Execute SPARQL queries or updates against any standard SPARQL 1.1 HTTP endpoint. | `--service URL`, `--query` / `--update`. | Remote HTTP only; no local lock. |

## Exit codes

An exit status of `0` indicates success. A SPARQL `ASK` query exits `0` whether the
result is `true` or `false`. Nonzero statuses distinguish usage errors, negative check
results, conflicts, and operational failures.

| Command | Exit status | Meaning |
|---|---|---|
| Any CLI command | `2` | Unknown flag, missing required argument, or other CLI usage error. |
| `check` | `1`, `2` | `1` for errors or failed integrity checks; `2` when only warnings were found. |
| `migrate` | `1` | One or more databases fall outside the supported format migration window. |
| `shacl validate`, `shex validate`, `infer --check` | `1`, `2` | `1` for non-conforming data or findings; `2` for an incomplete inference check. |
| `schema` | `2` | Schema inspection exceeded its configured budget. |
| `compare` | `1`, `2` | `1` when the RDF inputs differ; `2` on a comparison error. |
| `fmt --check`, `lint` | `1`, `2` | `1` when formatting changes or lint findings exist; `2` on a tool error. |
| `merge`, `revert`, `cherry-pick` | `2` | Conflicts prevented the branch operation from completing. |
| Local `update --dry-run` | `0`, `1` | `0` for an admitted or no-change preview; `1` for a refusal (preview on stdout) or operational error (diagnostics on stderr). |
| Local `update` or `load` (guard refusal) | `3` | Write-time validation guard rejected the commit; findings appear on stderr. |
| Remote `update`, `load`, or `patch` refusal | `1` | The server refused the write; HTTP status and message appear on stderr. |
| `memory` | `3`, `75` | `3` for a partial operation; `75` when the memory server is unreachable. |
| Backup and branch operations | `130` | The command was interrupted by a signal. |

For scripts, prefer structured output formats such as `sparkles query --results json` and
`sparkles check --format json` over exit codes alone when a command shares status `1`
between negative results and operational errors. To verify operational readiness, dataset
grants, and isolated backup restores against a known query and commit, follow
[startup and shutdown](../operations/README.md#startup-and-shutdown),
[access control](../server/README.md#graph-and-triple-protections), and
[test a restore](../operations/README.md#test-a-restore).
