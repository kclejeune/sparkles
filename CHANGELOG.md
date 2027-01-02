# Changelog

## Unreleased

## [0.1.1] - 2027-01-02

### Changes since 0.1.1-rc.3

- Windows builds that include encryption now open local backup directories without the “Access is denied” error that prevented backups in Desktop and on the server.
- The README describes the project's development status without tying it to a release number. The feature tables link to the guides for details.
- Windows Desktop builds use four Cargo jobs. On GitHub-hosted runners, release builds can reuse compiled objects that a manual build on `main` saved in the GitHub Actions cache.

### Configuration

- Configuration files can contribute distinct names to the same map of instances, datasets, prefixes, model providers, registries or connections. If two files define the same name, the error identifies both files. The CLI shows the source of each entry alongside its effective value.
- Sparkles resolves dashboard directories relative to the file that declares them. `SPARKLES_DASHBOARD_DIRS` overrides the configured directories, and `serve --dashboard-dir` takes precedence over both.

### Workbench and Desktop

- The workbench saves dashboard versions and applies each viewer's access rights when it runs the panels. The view editor includes an explorer for query results.
- Local Desktop workspaces support Ask, agent memory, GraphRAG, document ingestion, Cypher and scheduled backups. Each workspace uses its own model providers and keys for embeddings.
- Desktop imports compressed RDF files and offers optional checks for signed updates. Homebrew, Debian and Nix installations receive updates through their package managers.

### Built-in registries, offline mode and AI settings

- The catalog includes source registries for vocabularies, ontologies and datasets. Each registry can be disabled or redirected to a mirror. The bundled `core` registry lists vocabularies without a network connection.
- When a registry omits a checksum, the registry browser and the CLI can download the file and record its SHA-256 digest and size. Subsequent loads verify the digest.
- `serve --offline` blocks all outbound requests, including those to loopback addresses. `serve --disable-ai` blocks calls to model providers. Embedding models that run in the server process keep working.

### Loading and execution

- Sparkles parses compressed and streamed RDF/XML and documents with `rdf:ID` on several threads. The parser holds at most 64 MiB of document pieces in memory.
- The bulk loader merges wide permutation runs in parallel. Parallel grouping reduced execution time at 4 and 12 threads in the Intel benchmarks and used more peak memory.

### APIs and clients

- The Rust client provides typed methods for durable jobs, GraphRAG reports, change and merge requests, history retention, change feeds and cancellable ontology searches.
- The prefixes API, the CLI and the language server offer offline prefix packs and discover the namespaces in a dataset. The OpenAPI description also covers the model catalog and accepts any JSON value for `JobClaimed.payload`, including `null`.

### Format

The store and catalog formats are unchanged from `0.1.0`. Sparkles writes `models.json` in format 2 when it contains the `enabled` switch. Older builds refuse format 2 so they cannot silently ignore the switch.

### Compatibility

As in `0.1.0`, the Node.js type annotation for `Dataset.queries.run` imports `QueryOptions` from `@sparkles-db/common`. The earlier change from `@sparkles-rdf/common` did not affect runtime behavior.

## [0.1.1-rc.3] - 2027-01-02

### Workbench and Desktop

- Local Desktop workspaces include Ask, agent memory, GraphRAG, document ingestion, Cypher, backups, the EPSG registry, dictionary text analyzers and mappings that read SQLite and Parquet. Earlier builds reported Ask as built without the `mcp` feature.
- Desktop loads the model providers, secrets and backup repositories saved in a workspace and runs its schedules while it is open. Saving them makes **Reset Config** and **Wipe Data** unavailable for that workspace.
- Each open Desktop workspace uses only its own model providers and keys for embeddings. The library sets this with `Catalog::set_embedding_environment`, and a branch uses the embedding environment of its dataset.
- Draining a server or closing a Desktop workspace cancels ingestion and memory maintenance tasks, including those that wait for a confirmation, a document URL, a model provider or a PDF or Office conversion.
- The Homebrew cask removes the quarantine attribute from the installed app and declares its minimum macOS release in the form that Homebrew now expects.

### Format

The store and catalog formats are unchanged from `0.1.1-rc.2`. Sparkles writes `models.json` in format 2 when it contains the `enabled` switch. Older builds refuse that format so they cannot silently ignore the switch.

### Compatibility

The server accepts `--offline` to block outbound requests and `--disable-ai` to disable features that call a model provider. The registry browser and `sparkles dataset catalog pin` can fetch files that lack a published checksum and record their digests. Subsequent loads verify those digests.

As in `0.1.1-rc.2`, the Node.js type annotation for `Dataset.queries.run` imports `QueryOptions` from `@sparkles-db/common`. The earlier change from `@sparkles-rdf/common` did not affect runtime behavior.

## [0.1.1-rc.2] - 2027-01-01

### Fixes since 0.1.1-rc.1

- The workspace and desktop builds use `zbus` and `zbus_macros` 5.19.3 to address RUSTSEC-2026-0752.
- The Nix build includes `sparkles-otel` in the dependencies of the CLI.
- The benchmark charts mark missing Nemo measurements and omit the ratio when the host has no matching run.

### Format

The store and catalog formats are unchanged from `0.1.1-rc.1`.

### Compatibility

The public interfaces are unchanged from `0.1.1-rc.1`. As in `0.1.0`, the Node.js type annotation for `Dataset.queries.run` imports `QueryOptions` from `@sparkles-db/common`. The earlier change from `@sparkles-rdf/common` did not affect runtime behavior.

## [0.1.1-rc.1] - 2027-01-01

### Configuration

- Several configuration files can add distinct names to `instances`, `settings.datasets`, `settings.defaults.prefixes`, `models.providers`, `sources.registries` and `connections.connections` (item 1830). A name defined twice fails and the error identifies both files.
- `dashboards.provisioning.dirs` lists the directories of provisioned dashboards, relative to the declaring file. `SPARKLES_DASHBOARD_DIRS` overrides it, and `serve --dashboard-dir` overrides both. A directory that does not exist fails the start.
- `sparkles config show --effective` names the file that declares each entry of a merged map.

### Workbench and Desktop

- The web workbench has versioned dashboards with viewer-scoped access, view authoring and an explorer for view results.
- The model settings offer a bundled offline catalog that respects locks and fills only unset fields.
- Desktop can check for signed updates after the user enables it (item 1829). Homebrew, Debian and Nix installations stay with their package manager.

### Loading and execution

- Compressed and streamed RDF/XML documents, and documents with `rdf:ID`, are parsed in pieces on several threads. Peak memory grows with the number of threads, with at most 64 MiB of pieces in memory.
- Intel measurements confirm the cold-read targets of item 1776, the compact key set of filter-only hash joins (item 852) and parallel grouping (item 1066). Parallel grouping ran faster at 4 and 12 threads and used more peak memory.

### APIs and clients

- `sparkles-client` has typed methods for durable jobs, GraphRAG reports, change and merge requests, history retention, change feed streams and cancellable ontology search (item 47).
- The prefixes route, `sparkles config prefixes` and the language server offer offline prefix packs and discover the namespaces that a dataset uses.
- An embedding server can install an OTLP receiver with trace sampling and batched writes.
- The OpenAPI description covers prefix packs and discovery and the model catalog. It describes `JobClaimed.payload` as any JSON value, which matches the stored `null` of a submission without a payload.

### Format

The store and catalog formats are unchanged from `0.1.0`.

### Compatibility

As in `0.1.0`, the Node.js type annotation for `Dataset.queries.run` imports `QueryOptions` from `@sparkles-db/common`. The earlier change from `@sparkles-rdf/common` did not affect runtime behavior.

## [0.1.0] - 2026-12-31

Sparkles 0.1.0 is the first stable release of the RDF store, Fuseki-compatible server and ontology workbench. The same engine supports local and HTTP queries, OWL 2 reasoning, SHACL and ShEx validation, and versioned graph changes.

### Installation

Homebrew installs the server and CLI on Apple Silicon macOS and Linux. The desktop cask installs Sparkles.app on Apple Silicon macOS. The GitHub release archives also support installation with mise on macOS, Linux and Windows.

The Python, Node.js and JVM packages support Apple Silicon on macOS and both x64 and arm64 on Linux and Windows.

### Fixes since 0.1.0-rc.4

- On Windows, the client assigns new private directories and temporary files to the current user, even when running with elevated privileges. Creating a lock preserves a competing process’s existing lock.
- Desktop checks reset paths within the directories it manages and allows aliases above those directories. On Windows, permission checks and process discovery load the modules bundled with Windows PowerShell.

### Format

The store and catalog formats are unchanged since `0.1.0-rc.4`. Readers check format versions and refuse unknown versions. Take a backup or snapshot before upgrading across minor `0.x` versions.

### Compatibility

The public interfaces are unchanged since `0.1.0-rc.4`. Compared with the `0.1.0` bootstrap baseline, the Node.js type annotation for `Dataset.queries.run` imports `QueryOptions` from `@sparkles-db/common` in place of `@sparkles-rdf/common`. Runtime behavior is unchanged.

## [0.1.0-rc.4] - 2026-12-31

### Connections and local recovery

- The CLI and Desktop share named local and remote instances, storage discovery, saved logins and a workbench launcher. Servers can publish selected peers so browser users can switch workbenches.
- The CLI verifies the process that owns a running local catalog. Desktop can grant temporary access to that workspace with explicit consent.
- Desktop previews changes and requires typed confirmation before resetting preferences or wiping a workspace it created. Reopening the workspace recovers an interrupted wipe.

### Packaging and documentation

- Release checks compare the Kustomize base with the Helm chart. Prereleases leave rolling image tags and Homebrew taps unchanged. Maven Central publication splits artifacts into bounded bundles and checks each deployment on retry.
- Release bindings strip local symbols and retain the metadata UniFFI needs.
- The redesigned documentation landing page offers starting points by task. The learning guides use a shared software bill of materials dataset.

### Format

The store and catalog formats are unchanged since `0.1.0-rc.3`. Named instances use version 1 configuration. New versioned records track saved logins, local sharing, workspace ownership and recovery.

### Compatibility

Desktop's private save and view routes moved to a separate listener. Compared with the `0.1.0` bootstrap baseline, the Node.js type annotation for `Dataset.queries.run` imports `QueryOptions` from `@sparkles-db/common` in place of `@sparkles-rdf/common`. Runtime behavior is unchanged.

## [0.1.0-rc.3] - 2026-12-30

### Fixed

- `ui/scripts/precompress.mjs` converts the build directory URL with `fileURLToPath` so Windows desktop builds do not gain a duplicate drive prefix.
- `scripts/helm-template-test.sh` reads `appVersion` from `Chart.yaml` instead of hardcoding `0.1.0`, so the OCR image assertion matches release-candidate tags.
- Linux `musllinux` Python wheel builds preserve the `rust-musl-cross` linker when relocating `CARGO_HOME`. Python cancellation, deadline, and view tests handle Windows signals, macOS and ARM64 timing, returning signal handlers, and zero-time view polls.
- JVM tests resolve real temporary directory paths before storage operations on macOS and flush pending change logs before comparing disk measurements. `sparkles-ffi` builds a file URL for each native load source so Windows path separators and reserved characters produce valid base IRIs.
- Node.js `musl` builds link the `cdylib` dynamically with `-crt-static`. `sparkles-node` strips Windows verbatim prefixes, handles device namespaces, superscript device names, and UNC working directories, and constructs valid file IRIs. Node.js client and engine tests run portably across macOS and Windows.
- Linux build and test jobs in the Python, Node.js, and JVM binding workflows use configured Namespace runners for same-repository tags while keeping all `publish` jobs on GitHub-hosted `ubuntu-24.04` and fork pull requests on GitHub-hosted runners.

### Format

No on-disk format changes since `0.1.0-rc.2`.

### Compatibility

There are no compatibility changes since `0.1.0-rc.2`. Compared with the `0.1.0` bootstrap baseline, the npm scope changed from `@sparkles-rdf` to `@sparkles-db`, updating the inline `import('@sparkles-rdf/common').QueryOptions` type annotation on `Dataset.queries.run` in the Node.js bindings to `import('@sparkles-db/common').QueryOptions` without changing runtime behavior.

## [0.1.0-rc.2] - 2026-12-30

### Fixed

- Server releases and release smoke checks support GHCR-only publication when `DOCKERHUB_IMAGE` is unset, and validate `DOCKERHUB_IMAGE` when it is configured across release preflight, promotion, and smoke jobs.
- Desktop bundle workflows run `scripts/build-fmt-wasm.sh` through `mise exec` so `wasm-bindgen` 0.2.130 is available on macOS, Linux, and Windows.
- The desktop lockfile updates `zbus` and `zbus_macros` to `5.19.2`, `zvariant` to `5.15.2`, and `zvariant_utils` to `4.2.1` to address `RUSTSEC-2026-0740` and `RUSTSEC-2026-0741`, with `THIRD_PARTY_LICENSES-DESKTOP.md` refreshed accordingly.

### Format

No on-disk format changes since `0.1.0-rc.1`.

### Compatibility

There are no compatibility changes since `0.1.0-rc.1`. Compared with the `0.1.0` bootstrap baseline, the npm scope changed from `@sparkles-rdf` to `@sparkles-db`, updating the inline `import('@sparkles-rdf/common').QueryOptions` type annotation on `Dataset.queries.run` in the Node.js bindings to `import('@sparkles-db/common').QueryOptions` without changing runtime behavior.

## [0.1.0-rc.1] - 2026-12-29

### Readable values, memory and proofs

- The web UI shows literals for reading, with digit groups, dates in words, and chips for
  booleans, languages and datatypes. **Raw RDF** in the Display menu switches every value to
  exact RDF 1.2 syntax and is saved in the browser.
- Query results also name resources by `schema:name` when they have no `rdfs:label` or
  `skos:prefLabel`, and a long IRI without a prefix is cut in the middle.
- Memory cards state each fact in words with its confidence, source, time and state. The
  reifier, the source and both time intervals open behind **Inspect RDF & provenance**.
- **Entity matches** on the Memory page reviews the possible matches of a matching policy,
  with a comparison of the entities' attributes and Accept match, Reject match and Defer.
- `sparkles graph reason explain` prints proofs as a tree with a `via` branch for each rule,
  also with `--server`, which printed JSON for `--format text`. `--raw` keeps the earlier
  output, and `--format json` is unchanged. The supports of `--check --justify` print in the
  same style. With `--server` the command exits with 1 when no derivation is found and 2
  when the search passes its limits, as a local run does.
- **Why is this inferred?** and the justification panels state facts in words, with a switch
  to Manchester syntax or raw RDF. A one-line summary stands above each proof, and an
  asserted fact opens to its exact statement.

### Upstream conformance suites of the bindings

- The JVM, Python and Node.js test runs now include the contract tests that Apache Jena,
  rdflib, `@rdfjs/data-model` and `@rdfjs/dataset` publish for their own stores.
- An `xsd:dateTime` minus an `xsd:yearMonthDuration` is a dateTime. It was an error.
- The Jena binding reads a literal whose datatype cannot parse it, such as a Java object
  that a program stored. One such literal ended the whole read with an exception.
- The rdflib store reads literals back in their stored lexical form, so a triple that was
  read can be found and removed. It ran queries that call functions registered with rdflib in
  Sparkles' engine, which lost their results, and now leaves them to rdflib. `initNs` adds to
  the bound and default prefixes, a binding that cannot be stored matches nothing, and a
  syntax error is rdflib's `ParseException`. An update that Sparkles cannot parse never
  runs. A request that is left to rdflib is refused when it would reach a remote endpoint
  or load a graph from the web.
- In `@sparkles-db/common`, `equals` accepts a quad without `termType`, `fromTerm(null)` and
  `fromQuad(null)` return null, and `literal()` is the empty string. The exported
  `DataFactory` type declares these calls.
- The RDF/JS `store()` of `@sparkles-db/engine` emits an `error` event for a graph name that
  is no IRI, where it threw an uncaught exception, and `import` and `remove` accept streams
  that have only `read()` and events.

### Bulk loads of large compressed files

- The bulk loader reads several large compressed N-Triples and N-Quads files at a time on
  one pool of parser workers. The files share their batches, so a file no longer ends with
  a small batch per worker.
- The terms of a batch are sorted on cached eight-byte windows of their keys, which reads
  the keys less often than comparing them.
- Permutation builds decode sorted runs, collect statistics and write blocks on separate
  threads, and collect the next predicates while a large one is written in object order.
- The number of files read at a time also depends on the memory that their decompressors
  can ask for. A load of damaged files reports the first one in the order of the input.
- A 62M-quad sample of DBpedia in 37 zstd files loads in 23.0 s instead of 32.9 s with 12
  threads and a budget of 7,700 MiB on `atlas`, with identical index files. The parse takes
  10.8 s instead of 17.5 s.

### Resource catalog grants

- `source-grants.json` and `/$/source-grants` give users, roles, groups and tokens read-only
  or read-write access to catalog resources by id or id prefix. A resource without a
  matching grant is hidden and answers like an unknown id. Server administrators keep full
  access, and nobody else has access by default.
- The catalog and source routes and the `catalog_*` MCP tools check these grants in place of
  server `admin`. Loads and reloads need read-write on every source. Records and lists carry
  `access` with the caller's actions.
- A record, its header report and its licence report leave out the graphs that the caller's
  dataset grants hide. They named them before to a caller with a catalog grant and access to
  some graphs of the dataset. Writing such a record back keeps the graphs left out.
- A reader of a whole dataset may read its load manifests without a catalog grant. A reader
  of whole graphs through `query`, `gsp-r` or `gsp-rw` may read the licence report and NOTICE
  of a dataset resource for those graphs. The URL, title and size of a hidden source
  are left out. The NOTICE and the licence report now list SHA-256 digests.
- `GET /$/resources/{id}/usage` reports the graphs loaded from a resource and its logical and
  stored bytes, and `GET /$/sources/storage` reports the totals, savings, pinned and
  reclaimable bytes of the source store to server administrators.
- `async=true` runs a source load, reload or bundle as a task that reports the received and
  total bytes and the offset it resumed from, and that `DELETE /$/tasks/{id}` cancels.
- `POST /$/resources/{id}/check` asks the origin of a source for a new version with
  conditional requests and proposes one version for each new digest.
  `/$/resources/{id}/schedule` repeats checks under the grants of the schedule's creator and
  can add what they find. `POST /$/resources/{id}/versions/{version}/fetch` fills the source
  store without a load. `serve --source-check-bytes` limits the daily transfers of a source.
- `POST /$/resources/{id}/versions/{version}/mirror` promotes a version to a mirror graph,
  which only promotions write. A promotion is a durable job of the dataset with one commit,
  and the next server continues it after a stop. `POST .../retire` keeps a version's
  provenance, refuses new loads of it and pins its files while a graph, a mirror or a
  schedule depends on them.
- The web UI has a **Sources** page with a page for each source and version, and a **Sources**
  tab on each dataset. Callers with read-write access register, load, check, schedule,
  promote and retire there, with transfer progress, cancellation and retry. Readers inspect
  the same records, and the entry is absent for everyone else. `/admin/sources` redirects to
  it, and **Admin > Storage** shows the totals of the source store.
- A harvest preview of a DCAT document reports `dcat:version`.
- `storage` is a reserved name for new datasets.
- **Format.** `source-grants.json` has format 1. A server that cannot read the file hides the
  catalog from everyone except server administrators and leaves the file unchanged. An
  earlier release ignores the file and requires server `admin` as before.
- **Format.** `source-state.json` has format 1 and holds check schedules and upstream state.
  A server that cannot read the file runs no checks, creates no resources and leaves the file
  unchanged. An earlier release ignores it.
- **Format.** `mirror.json` has format 1 and is a managed settings file of a dataset. A
  release that does not know it refuses writes to a dataset with a mirror.
- **Format.** `resources.json` has format 4 once a version is retired. An earlier release
  answers `503 catalog-unreadable` for it. Other catalogs keep their formats.
- **Rust API.** `sparkles::catalog::RESERVED_NAMES` and `check_new_name`,
  `sparkles::managed::OwnerKind::Mirror`, `sparkles::mirror` and
  `sparkles::jobs::KIND_SOURCE_MIRROR` are new.

### Shared source store

- Catalog loads keep verified distributions in `.source-store` below the server data
  directory and reuse them across datasets. A file fetched over HTTP without a credential
  and under unrestricted terms also serves other URLs with the same digest. Every other
  file serves only the exact URLs that fetched it.
- Interrupted HTTP and S3 transfers resume at the last complete 512 KiB block, transient
  failures are retried, and a slow origin delays only loads of the same distribution.
- `serve --source-file-root` and `--source-s3-bucket` allow `file://` and `s3://`
  distributions. The server refuses to start with a file root that overlaps its own data.
  `--source-store-bytes`, `--source-partial-bytes` and `--source-pin` control storage.
- **Format.** `.source-store` has format 2, which stores files as shared zstd chunks. A
  build that does not know the format answers `503 source-store-unreadable` and leaves the
  store unchanged. Datasets, catalog records and load manifests keep their formats.
### Ordered views and maintenance at commit

- **Table views maintained at commit.** A view with `"maintenance": "commit"` is maintained
  inside each commit, after write-time validation and before the log is written, and is
  published with the commit. A failed pass suspends the view, or refuses the write with
  `409 view-maintenance` under `"onFailure": "reject"`. A dataset with such a view does not
  use group commit, which the fallback reason `view` counts. Opening a dataset first brings
  these views to the head, so they apply to its first write. The definitions are written as
  `view.json` format 3.
- **Ordered windows at any offset.** Windows keep their rows in counted blocks, so the cost
  of a pass no longer grows with `LIMIT` and `OFFSET`, and a refill uses the query engine's
  bounded top-k where its rows match the circuit's. A new version of a long ordered view
  copies only the pages around a change.
- **More ordered queries are maintained.** Views and live queries maintain `ORDER BY`
  without `LIMIT`, `LIMIT` without `ORDER BY` and `DISTINCT` ordered by an unprojected
  variable. `LIMIT` without `ORDER BY` reports the first rows by their N-Triples forms.
  Window rows carry witnesses, and reads at kept commits return rows in order.
- **Positions in every ordered live stream.** Queries evaluated again as a whole, diffs
  merged by `coalesceMs` and resumed streams carry positions. The event ids of an ordered
  stream are now `N.ORDER`, and WebSocket messages carry the same value as `resume`. A
  resume of an ordered stream with a bare commit number starts with a `reset`.
- Views are evaluated again once after the upgrade, because the circuits' checkpoints
  changed.

### Ctrl-C in Python queries

- A Python query with a `CancelToken` or a DESCRIBE callable, a query in a transaction and
  the opening of a cursor raise the `KeyboardInterrupt` of a signal that arrives just
  before their answer. CPython 3.14 could raise it after the call had returned, outside
  the `try` or `with` block around the query.

### Resident memory of the server

- `sparkles serve` reads its machine code into the page cache at start and no longer maps
  all of it. At 10.5M triples on quiet `forge` Intel (`i5-13500`,
  `CARGO_PROFILE_RELEASE_DEBUG=0`, `e50990dc8` against `aa28c2301`), the peak resident set
  under 16 readers fell from 1,157 to 1,048 MiB and the idle resident set from 299 to
  180 MiB. The first `values-star` request after a start rose from 4.772 to 5.100 ms
  (paired median difference `+0.656 ms`, 95% CI `+0.120` to `+0.978 ms`), while
  `path-plus` and `count-all` stayed within noise.

### Write-only backup repositories

- `sparkles repo add --write-only --recipient-file FILE`, or `write_only = true` beside
  `recipients` in the backup configuration, creates an encrypted repository whose backups
  only the recipients' identity files can read. The writer key still creates,
  deduplicates, lists, expires and collects backups and checks that their blobs exist.
  Restore, `data` verification and copying from the repository need an identity, and
  otherwise fail with `read-capability-required`, which is HTTP status 403.
- Verification fails with `incompatible-format` when this build cannot read the format or
  codec of a blob. It reported such a blob as corrupt.
- `sparkles repo key rotate-master` gives later backups the configured recipients. For a
  write-only repository, `--repository-identity-file` can stand beside another key, which
  then authenticates the repository.
- **Format.** The blobs of a write-only repository carry their data key wrapped to each
  recipient, as `backup-data-keys` format 1, and its key slots use `backup-slots` format 4.
  Older releases refuse such a repository. Other encrypted repositories keep format 3
  slots and unchanged blobs.
- **Rust API.** `RepositoryEncryption::write_only` and `EncryptionOptions::write_only` are
  new public fields, `Code::ReadCapabilityRequired` is a new variant, and
  `Repository::check_read_capability` is new. `EncryptionOptions::recovery_only` and
  `RepositoryEncryption::recovery_only` are now false when a key or passphrase stands
  beside an identity. Such a combination is refused when an ordinary repository is opened
  instead of when the options are checked.

### GraphQL Phase 2

- **Windows per parent.** Child queries of a GraphQL request start from their parents as
  engine ids, and `first`, `last` and `offset` of a nested list are applied per parent by
  the engine. `QueryOptions` has a new public field `seed`. The batched `LATERAL` top-k
  also accepts bodies with grouping and optional parts.
- **Nested connections.** A list of nodes of a mapped type has a `<name>Connection` field
  with `totalCount`, `pageInfo` and cursors per parent. A list whose target is the
  `Node` interface or a union has none.
- **Stored GraphQL queries.** A stored query with `language: "graphql"` holds a document,
  runs by name at `/{ds}/queries/{name}` and through `extensions.sparkles.storedQuery`, and
  is an MCP tool. `persistedOnly` limits callers without `admin` to them. A schema change
  that breaks one answers `409` unless `force=true`. `persistedOnly` also covers
  mutations, and a stored document may hold none in any operation. An MCP call on a
  branch runs the definition of that branch.
  `queries.json` with a GraphQL definition has format 4 and `graphql.json` with
  `persistedOnly` has format 3, which earlier releases refuse. The schema editor of the web
  UI has a **Stored queries only** setting. `stored::Definition` has the new public fields
  `language` and `operation_name`, and `stored::Kind` the variant `Graphql`.

### Request overhead

- The HTTP middleware layers now share the service below them, so a request no longer copies
  the rest of the middleware stack at every layer.

### Read-only openCypher

- Added `GET` and `POST /{ds}/cypher` and `sparkles cypher`, which run read-only openCypher
  queries over RDF without a mapping or a copy. Relationship properties and parallel
  relationships come from RDF 1.2 reifiers. The language covers matching, optional matches,
  aggregation, `WITH`, `UNWIND`, `UNION`, bounded variable-length paths and reachability.
- Results are JSON with nodes, relationships and paths, or any SPARQL result format.
  `EXPLAIN`, `PROFILE` and `sparkles cypher --sparql` show the SPARQL query that a Cypher
  query compiles to.
- Added per-dataset Cypher settings at `/$/cypher/{ds}` for the namespace, names of IRIs,
  language preference, properties with several values and path length, and
  `serve --cypher-max-path-length`.
- Write clauses and unsupported features fail before any data is read, with the code
  `cypher-unsupported`.
- The Rust API opens a Cypher query as a resumable cursor of typed rows. The past state,
  the names, the query and its results share one deadline and one memory limit.
- Added `mise run test:tck`, which runs the read scenarios of the openCypher TCK.

### Neo4j drivers over Bolt

- Added `serve --bolt-bind`, a read-only listener for Neo4j drivers over Bolt 5.4, 5.6 and 5.8.
  Databases are datasets and branches, and logins, grants, graph views, rate limits, budgets
  and TLS are those of the HTTP listener. It also answers over a WebSocket.
- Results stream as the client pulls them. Transactions read one commit, and bookmarks name
  commits, which HTTP updates return too.
- Added `--bolt-default-dataset`, `--bolt-advertised-address`, `--bolt-max-connections`,
  `--bolt-idle-timeout` and `--bolt-transaction-idle-timeout`.
- `/$/running` shows the transaction metadata of a Bolt client in `metadata`, the access log has
  the field `protocol`, and the `sparkles_bolt_*` metrics count connections, logins and messages.
- Cypher over HTTP and in the CLI has the procedures `db.labels()`, `db.relationshipTypes()` and
  `db.propertyKeys()`.
- Added `mise run test:bolt`, which runs the official drivers against a server, and
  `mise run bolt:fuzz`.

### Identity provider outages

- Keys of an OpenID Connect provider or a Cloudflare Access team now verify tokens for at
  most 24 hours after the server last fetched them. They used to verify for as long as the
  provider was unreachable. Older keys are refused with `503`, and `jwks_max_stale_age` in
  `[oidc]` and `[cloudflare_access]` changes the limit.
- After a failed fetch of the keys, the server waits from one second up to a minute before
  the next one, and requests no longer wait for a provider that is down while cached keys
  are usable.
- Added the `sparkles_auth_jwks_*` metrics, which report the age of the keys and failed
  fetches.

### HTTPS and forwarded schemes

- `sparkles serve` now believes `X-Forwarded-Proto` only from a trusted proxy, which
  `--rate-limit-trusted-proxy`, the rate limit configuration's `trustedProxies` or the auth
  configuration's `proxy.trusted` names. It ignores the header from any other peer and logs
  a warning once. A deployment behind a proxy that none of them names, and that does not
  set `server.public_url`, must do one of the two. Otherwise its session cookies lose
  `Secure` and its service descriptions and graph names use `http`.
- A connection to the server's own HTTPS listener always counts as `https`. A client could
  claim `http` before. `server.public_url` still takes precedence for session cookies and
  origin checks.
- The `--metrics-addr` listener decides the scheme in the same way.
- Added `--hsts-max-age SECS`, which sends `Strict-Transport-Security` on every response of
  the HTTPS listener. It is off by default.

### Column and vocabulary decoding without unsafe code

- The decoders of FSST-coded vocabulary suffixes and of the experimental BP128 columns are
  now safe Rust. The stored formats and the decoded results are unchanged, and codes that
  are damaged or cut short still decode to a shorter or wrong key that `sparkles check`
  finds.

### Connection limits

- `sparkles serve` now limits its connections before any request is read. It keeps at most
  4096 connections open, and at most 256 from one address or IPv6 /64. Loopback peers and
  trusted proxies are outside the limit per address. `--max-connections` and
  `--max-connections-per-peer` change the limits, and `0` turns one off.
- A client that does not finish a request's headers within 75 seconds is disconnected. The
  server used to wait for them without a limit. `--http-header-timeout` changes the time.
- Connections without a request in flight close after 75 seconds, which
  `--http-idle-timeout` changes. A proxy that reuses connections to the server should drop
  them sooner than that.
- Added `--http-max-headers`, `--http-max-header-kb`, `--http2-max-streams` and
  `--http2-ping-interval`.
- Added the `sparkles_http_connections*` metrics. They count refused connections apart from
  the requests that a rate limit or a query budget refuses.

### Live query profiling

- The query page draws the plan of a query that runs longer than a second while it runs,
  with each operator's state, rows, time and memory and a mark on the slowest one. **Stop**
  keeps the plan with its last counts, and **Stop and explain** also explains it. **Plan on
  pattern** shows the same counts on the drawing.
- **Admin > Server** lists the running queries. The list and the one on the dataset page
  open the live plan of a query and stop it.
- A query sent with `Sparkles-Progress: true` reports its operators at
  `GET /$/running/{id}`, as JSON or as server-sent events. The new state `ended` marks a
  query that has finished, which stays readable for 60 seconds.
- Added `sparkles query --progress`, which prints the operators of a local query, and
  `QueryOptions::progress` for Rust callers.

### Linked views

- Persistent datasets write vector projections beside the index as
  `gen-NNNN/vectors/<index>.<method>.spkp`, format version 1, and read them back after a
  restart while the data is unchanged. A file of an unknown version is not read.
- Added `GET /$/vector-projections/{ds}`, which lists the vector indexes a caller can project.
  A caller limited to some graphs or triples sees the indexes that hold a vector it can read,
  so the embedding map offers them instead of asking for a name, and Explore links to the map.
  An index configured without an HNSW graph is listed with the PCA alone.
- Dropping a vector index on a linked branch no longer deletes the index file of its base.
- At a phone's width Explore's facets open in a full-screen tab beside **Graph** and **Map**.
- A lasso over 20,000 of 50,000 points on the embedding map takes a median of 51 to 69 ms where
  it took 175 ms, on a laptop under other load. `mise run ui:perf:gpu` measures it on a GPU.

### Agent memory coverage, timelines and episodes

- `link_entities` now gives each candidate a `coverage` with the number of facts and graphs
  the caller's view records about it and their review state. `coverage: false` leaves it
  out. `ask` returns the coverage of the entities a question names, over MCP and HTTP.
- Added the `entity_timeline` tool, `POST /{ds}/memory/timeline`, `sparkles memory timeline`
  and matching methods in Rust, Python and Node.js. A timeline lists the facts and claims
  about an entity and keeps the time a record was made apart from the time its source says
  it held.
- Added the `ingest_episode` tool, `POST /{ds}/memory/episode` and `sparkles memory
  episode`. They record a message with the facts it states as evidence claims in one
  commit, and assert nothing before a review.

### Lookups and exports in the bindings

- `Graph.contains` in the JVM keeps the engine's ids of the terms a thread probed last and
  sends them in place of the terms. It uses up to about 600 KiB for each thread.
- Node.js results and quads make the terms of a batch at once without a caller's data
  factory. Short texts are slices of copied pieces of at most 256 UTF-16 units. Each piece
  stays in memory while a term cut from it is kept, so terms kept from many pieces can each
  hold one.
- Python pattern lookups on a dataset in memory copy the pattern's IRIs into the quads.

### Cancellation in the Node.js packages

- Requests of `@sparkles-db/client` keep their abort signal and timeout after a garbage
  collection. A stalled answer could wait forever before. A write that is aborted before it
  is sent no longer reaches the server, and `transferIdleTimeout` also bounds the read of
  the CSRF token.
- Calls of `@sparkles-db/engine` and `client.request()` read their options once, so a
  caller may change its options object while a call runs.
- Updates, loads, clones and restores of the engine report their result once they have
  committed, even if an abort or a timeout races with the answer. Closing the dataset does
  not hide a committed update or load either. A clone or restore still fails when its
  catalog closes first, although the catalog may hold the new dataset.
- A transaction that begins while its dataset closes no longer keeps the writer, and results
  that arrive after their transaction or dataset ended are closed. A failed match that
  nobody reads no longer raises an unhandled rejection.
- `ds.changes({ after })` starts after the given commit. It threw an `UnsupportedError`
  before.

### Small transaction writes in the bindings

- `sparkles::embed::TxnWorker::try_here` runs its closure on the transaction's thread and
  waits for the result. It ran the closure on the calling thread before, although the
  transaction holds a writer lock and a registration that belong to its own thread.
  Single writes in a Node.js or Python transaction on a dataset in memory go through it.
- **Compatibility.** The closure and its result now have to be `Send + 'static`, as `run`
  and `submit` require.

### Graph views

- A CONSTRUCT view with `mode: graph` keeps its result as the triples of a named graph,
  written after each commit in commits of the new kind `view`. Other writes to that graph
  are refused with `view-graph`, and `?dropGraph=true` deletes its triples with the view.
- On a dataset whose policy restricts reads, a graph view needs `declassify: true`. A graph
  that a view wrote without it is readable only by administrators, now and at past commits,
  until one releases it with `POST /$/view-graphs/{ds}/declassify`.
- `GET /$/view-graphs/{ds}`, `sparkles views graphs` and `sparkles views declassify` manage
  the marked graphs, and `sparkles views put --as-graph` defines a graph view. The Python,
  Node.js and JVM libraries gained the same operations.
- The `view-build` task of a view can be cancelled, which suspends the view until a
  rebuild, and it now fails when the view is suspended or failed.
- A dataset with a graph view needs dataset reader 21, so older releases refuse to open it.
  A primary refuses to replicate a dataset that has an undeclassified view graph.

### JSON-LD 1.1 algorithms and framing

- Added the JSON-LD 1.1 expansion, compaction, flattening, RDF conversion and framing
  algorithms to the Rust library as `sparkles::jsonld`. Remote contexts are refused unless
  the application supplies a loader, and depth, steps, contexts and output size are bounded.
- CONSTRUCT, DESCRIBE, Graph Store and Linked Data responses can be expanded, compacted,
  flattened or framed, with a JSON-LD profile in `Accept` or the `jsonld`, `jsonld-context`
  and `jsonld-frame` URL parameters. `sparkles serve --jsonld-context IRI=FILE` registers
  the remote contexts that requests may name.
- Added `--jsonld-mode`, `--context`, `--frame` and `--jsonld-context` to `sparkles convert`,
  `dump` and `query`. These forms are built in memory, while plain JSON-LD still streams.

### Export of graph projections

- Added `POST /$/algo/{ds}/export` and `sparkles algo export`, which write the nodes and
  edges of a graph projection as Arrow IPC streams. The export reads one commit through the
  caller's grants, and the schema metadata names the commit, direction, aggregation,
  weights and definition. The node numbers hold within one export, whose two tables share
  the UUID `sparkles.export` and are always written together.
- Added `Algorithms::export` in Rust and `ds.algorithms.export_projection` in Python, whose
  tables any library that reads the Arrow PyCapsule interface can open. The module
  `sparkles.projections` registers them in a DuckDB connection or writes Parquet files.
- `--max-export-mb` also limits the body of a projection export.

### Watches on entities

- A watch can have the scope `inferred`, which adds to the asserted subtree what the kept
  classification of the graph places below the entity. It needs access to the whole dataset
  without triple protections. Matches that needed the classification have `inferred: true`.
- A caller whose triple protections name only predicates and graphs can now watch. The
  watch matches the changes those protections show, and matches made while more was shown
  are withheld. Protections of classes or patterns are still refused with
  `watch-unsupported-protections`.
- A caller who does not read every graph can no longer follow a dataset that projects
  reviewed claims into a graph the caller reads, as the change feed already refused.
- Added `mailOwn` to a watch, which also mails the matches of the owner's own commits. It is
  off by default. Making the same watch again with `mailOwn` changes it.
- The address of a watch's owner is also taken from the `email` of a Cloudflare Access
  assertion, and from the OIDC UserInfo endpoint when the ID token has no `email`.
- **Format.** `watches.json` is written as format 3 while a watch uses `inferred` or
  `mailOwn` or holds a match made under triple protections. Older releases refuse format 3.

### Governed metrics

- A stored SELECT query can carry a `metric` with its aggregate, measure, unit, grain,
  dimensions, aliases and approval status. Runs group by declared dimensions with `by`, or
  with `sparkles queries run --by`, and answer JSON that names the metric version, its
  digest and the dataset commit.
- A run that would count a fact twice answers `422 metric-fan-out`, or splits the fact over
  its groups with `fanOut: "allocate"`.
- Runs use the newest approved version, so a draft changes no answer.
  `review: "independent"` requires a second administrator to approve the exact draft. The
  review compares accounts, so two credentials of one administrator count once.
- The query of a metric must return the same facts on every evaluation of a commit. Clocks,
  random values and other unstable constructs are refused when the metric is stored.
- MCP offers each approved metric as a tool. Ask answers a question that names one, by its
  name, an alias or an example question, without calling a model.
- A metric can name an incremental view that holds its facts, which unrestricted runs at
  the head read in place of the query.
- The `metric` field is part of format 3 of `queries.json`.
- Fixed `sparql_query`, `explain_query`, stored queries and their result notifications over
  MCP, which left out RDFS on read on a dataset without materialized inferences. They now
  answer as HTTP does. `sparql_query` and `explain_query` on a branch follow the settings
  of that branch and no longer those of `main`.

### Guarded stored updates

- A stored update can carry `preconditions`, which are ASK queries or SHACL shapes with a
  refusal message. They run under the writer lock on the head that the update would
  change, and a refusal answers `412` and writes nothing. A dry run reports the same
  refusal in its preview.
- `review: true` in a stored update refuses runs on `main` with `409 review-required`, so
  its changes arrive through a branch and a merge. Over HTTP, a branch without a
  definition of the name runs the stored update of `main`.
- Runs of stored updates accept `ifVersion` and `ifDigest`, which refuse a definition
  that changed since it was reviewed. Their responses now carry `Sparkles-Query-Digest`.
- The preconditions and the update share one timeout and one allowance of produced rows. A
  running precondition stops at the deadline of its write or when the write is cancelled.
- **Rust compatibility.** `GateControls` has a new public field `cancellation`, and
  `sparkles_shacl::with_gate_cancel` takes a `Cancellation` in place of a flag.
- Governed runs name their definition in the commit message. The audit log records every
  run that is not a preview, with refusals by a grant, a pin or the review policy.
- Fixed stored updates over MCP, which wrote to `main` for agents whose `sparql_update`
  calls are held for review. They now go to the same approval queue.
- `ifHead` on a stored update no longer replaces an `If-Match` header of the same request.
- `queries.json` is now format 3. Formats 1 and 2 are read, and earlier releases refuse a
  file that this release has written. A stored update with a parameter named `ifVersion`
  or `ifDigest` has to rename it, because both are request parameters now.

### Segment tier on S3

- `serve --segment-tier-config FILE` keeps the cold ranges of `partitioned` datasets in a
  versioned S3 bucket behind a bounded local cache. Background tasks of kind `tier` upload
  each new generation's ranges, verify them and then remove the local files.
- `GET /$/tiering/{ds}` reports what has moved, what waits and why, and the Storage page of
  the web UI shows it. Metrics count transfers, moved bytes and cache downloads.
- A download of a cold range stops once every query that waits for it has ended, and each
  waiting query keeps its own timeout and cancellation. At most 16 downloads run at the
  same time.
- A range larger than the segment cache stays on local disk, and the status reports it.
- `sparkles_backup::S3SegmentBackend` gives library users the same backend.

### Internal errors

- Unexpected failures no longer send their cause to clients. REST and MCP answer a fixed
  message with the code `internal`, and GraphQL with the code `INTERNAL_SERVER_ERROR`.
  Each names the request's id, and the server's log holds the storage, dependency or panic
  text under that id. Failed tasks show the same message with the task's id.
- A restored backup that does not open keeps the code `restore-mismatch` in the restore
  task and in the verification's report, without the text of the storage failure. The
  check report of a verification no longer names the server's staging directory. Neither
  do the errors for an existing restore directory and for too little free disk space.
- The errors `catalog-unreadable`, `catalog-write-failed`, `governance-unavailable`,
  `governance-not-saved`, `watches-unavailable`, `watches-not-saved`,
  `import-map-unwritten` and `locked` keep their codes and no longer include file paths or
  the text of the failure.
- The status routes of a failed view, a failed text, vector or spatial index, a local model
  and a replica no longer show the text of the failure. They have a fixed message, and the
  server's log holds the cause. Views and indexes add a `code`, `view-failed` or
  `index-failed`. The last error of an embedding index adds the `code` of its kind.
- The replication status adds `lastErrorCode`, which tells an unreachable primary from
  refused credentials, a full disk, a divergence and seven other failures.
- `dataset-busy` for a dataset that another process holds no longer names its directory or
  the process id, in the answers of the server and in the offline `backup` commands.
- The last error of an embedding index and a failed search with text no longer repeat the
  provider's answer or name the file of a secret. A failed download of a local model has a
  fixed message too.
- MCP errors over HTTP name the `X-Request-Id` of the request instead of its JSON-RPC id.

### Clones with job records

- A clone can copy the source's job records with `jobs=copy` on
  `POST /$/datasets/{ds}/clone`, `--jobs copy` on `sparkles clone` and
  `sparkles dataset clone`, `jobs="copy"` in Python and `cloning::Spec::jobs` in Rust.
  Runs, attempts, publications and deliveries get new ids, no lease of the source is valid
  in the clone, and unfinished work waits paused for `POST /$/jobs/{ds}/recover`. Runs of
  maintained analyses are left out. The default stays an empty ledger.
- The embedded Node.js and JVM bindings take a boolean `jobs` option on their clone calls,
  which is off by default. `cloneTo` returns the counts of the copied records, and a clone
  returned as a dataset has them in `clonedJobs`. The web UI's clone dialog offers the
  option to administrators of the source and shows the counts.
- Resuming a paused run now takes the hold of its pinned input commits first, in a restore
  as well as in a clone. It is refused with `409` when the dataset does not hold them, which
  includes every pinned run after a restore under a new identity. Such a run was dispatched
  before with inputs that nothing kept readable.
- The clone task's `detail` counts the copied records. `store::CloneOptions::control`,
  `store::CloneReport::jobs` and `cloning::Spec::jobs` are new public fields, so struct
  literals need them or `..Default::default()`.

### Container images on Debian 13

- The `Dockerfile` builds on Debian 13 (trixie) by default. `--build-arg
  DEBIAN_RELEASE=bookworm`, or `DEBIAN_RELEASE=bookworm` with Compose, selects Debian 12 for
  both the standard and the OCR image.
- The cargo target caches of the image build are separate for each Debian release, so the
  first build after this change compiles everything again.
- The Nix OCR image holds the same server binary as the standard one, and both Nix images
  probe their health every two seconds during startup, as the `Dockerfile`'s do.
- The Nix packages and images no longer pull in the Rust toolchain through the formatter's
  WebAssembly module. The standard Nix image is 390 MB instead of 2.6 GB.

### Dependency advisories

- Server releases now wait for a scan of the shipped Cargo and pnpm lockfiles for known
  advisories, which also runs daily. Accepted findings are listed with an owner, a
  rationale and an expiry date in `.github/advisory-exceptions.toml`.
- The scan now also covers the Debian packages of the container images, the npm packages in
  the UI bundle, which include Svelte and SvelteKit, and the vendored `spargebra` and
  `oxrdfxml`. The Python, JVM and npm packages wait for a clean scan before they are
  published.
- The scan covers the amd64 and arm64 images, and a fix that Debian has published for only
  one of them fails it. Settings of the host for the scanners no longer change its result.
- Fixed the scan, which stopped after the first Cargo lockfile with "cargo-audit names no
  database date" and so reported no findings.
- The workflows that publish packages, images and releases pin their GitHub Actions to
  commits.
- Resolved every finding that failed the scan, without an exception. `quick-xml` is 0.42,
  `serde_json` 1.0.157, `url` 2.5.9, `rmcp` 3.9, `rusqlite` 0.41, `tantivy` 0.27 and `geo`
  0.34, which bring fixed releases of `libsqlite3-sys`, `lru` and `heapless`. The web UI is
  built with SvelteKit 3 and Vite 8.4.
- RDF/XML follows XML's rules for white space. A line break or tab written in an attribute
  value is read as a space, `\r\n` and `\r` in text are read as `\n`, and text after a
  comment, a processing instruction or a CDATA section belongs to the literal. Such text was
  refused or lost its white space.
- SPARQL Query Results XML writes a carriage return inside a value, and a tab or a line feed
  inside an attribute, as a character reference. An XML reader changed them before.
- RDF/XML and TriX documents may have at most 1,024 namespace declarations in scope at once.
- An overlay that has to combine or clip an area with a coordinate past 2^500 is refused,
  with a type error. That is about 3.3e150, which `geo` no longer computes.
- An overlay keeps the exact vertices of a polygon that it takes over unchanged. Vertices
  within its relative tolerance were merged before.
- Text indexes keep their stems. The language analyzers use the same Snowball stemmers as
  before, although Tantivy 0.27 moved to others, so no index needs a rebuild.

### GraphQL page in the web UI

- The web UI has a **GraphQL** page for the selected dataset and branch. Its playground runs
  queries and mutations with variables, completes from the installed schema, shows results
  as JSON or tables and links each error to its line. A mutation can be previewed and then
  committed on the condition that the branch has not moved.
- The page also lists the types of the API schema, and lets an admin draft, edit, install
  and remove the mapping schema and its options. Other readers see the configuration
  without editing it.

### RDF/XML loads on several threads

- The bulk loader parses plain RDF/XML files of any size from 4 MiB on several threads. It
  cuts the document between the children of `rdf:RDF`, and the quads, blank nodes, prefixes
  and first error are those of one parse. Before, only documents of at most 8 MiB were cut.
- The pieces are read in place instead of from copies, and they share the document's budget
  for expanding entities.
- Added `QuadSink::poll`, which a parser calls while it works without handing on quads, so
  that a load can be cancelled while the first error of a refused document is found.
- Documents with `rdf:ID`, lenient loads, and compressed or streamed documents past the
  buffering cutoff are still parsed on one thread.

### Post-quantum key wrapping for encrypted backups

- Encrypted backup repositories can wrap their master key to an offline recovery identity
  with ML-KEM-1024, with ML-KEM-1024 and P-384 together, or with P-384 alone.
  `sparkles repo key generate` writes the key pair, `--recipient-file` on `repo add` and
  `repo key add` uses its public half, and `--repository-identity-file` restores
  read-only with the private half.
- Added the key policies `standard`, `post-quantum` and `cnsa-2.0`, set with
  `repo add --key-policy` or `policy` in the backup configuration. They limit the
  algorithms that Sparkles accepts for a repository and its key slots.
- **Format.** New encrypted repositories use the scheme `sparkles-repo-v2`, with
  HKDF-SHA384 and HMAC-SHA384, and new key slots use format 3. Older releases refuse both.
  Existing repositories keep their scheme and stay readable and writable. Adding a key to
  one, or rotating its master key, writes a format 3 slot, after which older releases
  can no longer open it.
- An initializer that loses a race for an encrypted repository and cannot open the winner
  removes the intent object it left behind.

### Progress of running queries

- `GET /$/running` reports each query's `phase`, `rowsEmitted` and `memoryBytes`, with
  `memoryLimitBytes` and `timeoutMs` when it has those limits. The query's text is still
  never kept or shown. The web console's dataset page shows the figures beside
  **Cancel query**, and the Query page shows them for a read that runs longer than a second.
- Added `sparkles running` to list the queries of a server, with `--watch`, and to cancel
  one.
- Added `sparkles tasks` to list background tasks, follow one with a progress bar and
  cancel one. `-q` or `--quiet` keeps the progress of either command off standard error.
- In Rust, `QueryOptions::telemetry` takes a `QueryTelemetry` that another thread can read
  while the query runs.

### Client certificates and post-quantum TLS

- **Breaking:** the HTTPS listener, the CLI, the Rust client and replication now use TLS 1.3
  with AES-256-GCM only. `--tls-profile legacy` brings TLS 1.2 back for an old peer.
- **Breaking:** client certificates with RSA keys below 3072 bits are refused, including
  those of replication peers. `--tls-client-min-rsa-bits 2048` admits them.
- Added `--tls-profile` with hybrid post-quantum, pure ML-KEM, CNSA 2.0, classical and
  legacy sets. The default prefers X25519MLKEM768 and falls back to P-384. SecP384r1MLKEM1024
  and SLH-DSA are not available in the TLS library.
- Added the `[tls]` table, which makes a verified client certificate a `cert` principal. It
  reads the subject, common name, email, UPN, Kerberos principal, FASC-N, EDIPI, serial
  number, DNS name or URI, and can require extended key usages and certificate policies.
- Added `--tls-client-auth`, and `--tls-client-crl` for CRL files and directories that are
  read again when they change. Once a CRL path is configured, a certificate whose issuer has
  no current CRL is refused unless `--tls-client-crl-mode best-effort` is set. Without one,
  revocation is not checked.
- The CLI, `sparkles ping` and the MCP bridge can present a client certificate from a file,
  or from a CAC, a PIV card or a YubiKey through a PKCS#11 module, with `--tls-identity`,
  `--tls-pkcs11-module` and `--tls-pkcs11-uri`.
- Added OpenID Connect front-channel logout at `/$/auth/oidc/frontchannel-logout`.
- `whoami` can answer the principal kind `cert` and the method `mtls`.
- `tokens.json`, `sessions.json` and `watches.json` are written as format 2 while a client
  certificate owns one of their entries, and as format 1 otherwise. Older releases refuse
  format 2 as an unknown format.

### GraphQL mutations

- **Generated GraphQL mutations.** A GraphQL configuration with `mutations` has `createT`,
  `updateT` and `deleteT` for each mapped object type, except that a type whose only field
  is `id` has no `updateT`. A request's mutations run as one write transaction with the
  access rules, write-time validation, previews, preconditions and receipts of a SPARQL
  update. `graphql.json` moves to format 2 once a kept version enables them.

### Cold counts and reader memory

- Planning a pattern with a variable predicate no longer looks `rdf:type` up in the
  vocabulary. `SELECT (COUNT(*) AS ?n) { ?s ?p ?o }` therefore reads no index or vocabulary
  data on a cold server, and the count of each predicate's triples reads only the
  predicates' names.
- Index blocks that hold one predicate share a single decoded predicate column in the block
  cache, and point and segment reads no longer ask the drive for it. Scattered probes of a large
  predicate issue fewer cold reads, and the cache holds one column where it held one for
  each block.
- `sparkles serve` returns freed pages to the system after about 250 ms while requests run,
  instead of mimalloc's one second. `MIMALLOC_PURGE_DELAY` still overrides the delay. The
  shorter delay trades page faults for memory.
- Read hints now reach the files of `partitioned` stores, the default format, where they did
  nothing before. A query that probes a few hundred scattered keys on a cold server reads
  them at once instead of one page fault at a time.
- In a store whose quads all lie in one graph, the block cache fills the graph column
  instead of reading it.
- `sparkles serve` checks the planner statistics on a background thread once it is ready, and
  a compaction checks the ones it writes. A first join query that arrives after the check no
  longer waits while `stats.bin` is read and hashed. One that arrives right at readiness can
  still wait for most of the check.
- On atlas, cold outlink queries over 41.5M triples that arrived a second after readiness
  took 31% to 56% less time with an earlier build of these three changes. That build started
  the check before readiness, and the current order has not been timed. The effect on
  resident memory and on Intel hosts is not measured yet.

### Query extensions

- **Batched callbacks, aggregate arities and Java functions (item 25).** Registered scalar
  functions with a batch form receive up to 1024 rows per call in projections, BIND,
  FILTER, group keys and aggregate arguments. Registered aggregates take 0 to 128
  arguments with `AGG <iri>(…)` and receive their rows in batches. `SparklesFunctions`
  registers scalar functions and aggregates in Java, and Jena functions marked with
  `SparklesPureFunction` run from the Sparkles engine instead of sending the query to ARQ.

### SPARQL and ARQ completeness

- Added ARQ's `EXISTS { … }` and `NOT EXISTS { … }` group elements to the query parser,
  the formatter and the linter. An element filters the solutions of the elements before
  it, where a `FILTER` tests the whole group.
- Added ARQ's `shortest(…)` property paths, which give each pair of nodes that the path
  connects once. Unbounded ranges inside them visit each node once after their required
  steps.
- A streamed `SERVICE <loop:…>` returns the solutions of its first requests before it
  sends the next ones, so a `LIMIT` or a closed cursor saves the remaining requests.
- A streamed `SERVICE SILENT` whose answer outgrows the memory budget moves its rows to a
  spill file instead of failing. It still returns its first row only once the endpoint has
  ended its answer, so that a failed call is one empty solution.
- Fixed blank nodes of a streamed `SERVICE <loop:…>`, which could differ between rows
  that share an input.
- Fixed `distinct(…)` paths under `GRAPH ?g`, which left `?g` unbound.
- Fixed the query text that Sparkles writes for a filter followed by other elements, such
  as in a request to a `SERVICE` endpoint. The text let the filter read variables that
  the later elements bind.
- `afn:system-timezone` and `afn:nowtz` read the timezone without thread-local storage,
  which keeps the Node addon within its limit for that storage. The packed `tzdata` file of
  Android and OpenHarmony, which are not supported platforms, is no longer read, so zone
  names and the system's timezone read as UTC there.

### Reasoning in Ask and Explore's facets

- The Ask page, the Ask drawer and Explore's facets have a **Reasoning** selector. They share
  its mode and rule profile with the query page's options, so choosing a mode in one place
  now changes the others.
- Ask answers and facets name the mode they read with when it is not the dataset's default.

### Embedding map

- The embedding map can colour its points by Leiden communities, with a choice of relations,
  resolution and seed that the address keeps. `Shift+M` toggles the colouring.
- Callers limited to some graphs or triples now get an embedding map. The projection routes
  compute a PCA from the vectors such a caller may read and no others, where they used to
  answer `403`. The neighbour layout still answers `403` to them.
  The query memory pool pays for the view's mask, its policy, the graphs it reads and the
  computation before they are allocated, and a refusal for lack of memory answers `507`
  without a size.
- The memory a projection is admitted for now includes the set of deleted vectors, and
  cancelling one also stops the counting and the reading of its rows.
- Kept projections now leave the query memory pool room for the initial grant of a request.
  A pool no larger than that grant, 16 MiB by default, keeps no projection and answers `507`,
  where a kept neighbour layout used to block every later query.
- Added `projection_for` to the Rust library, which projects the vectors that a
  `GraphAccess` reads under the controls and the allowance of a `Preparation`.

### Shape and schema diagrams

- The Workbench's schema diagram has a validation overlay. It compares the constraints of the
  write-time SHACL or ShEx shapes with the observed values of each class, or counts the results
  of a SHACL validation of the commit by class.
- Added a diagram of shapes and constraints to the SHACL shape editor, with badges for sample
  results, and a diagram of a ShExC schema to the dataset page's ShEx validator.

### Mappings page

- Added a **Mappings** page to the web console's Workbench. It lists, creates, edits and
  deletes stored mappings, opens older versions, and runs a mapping on a chosen branch. A run
  needs a preview first and is refused when the branch has moved since the preview.
- The page shows the last run with its warnings and the earlier runs that the branch's commits
  record.

### Queries that an ontology leaves without a match

- Added the lint rule `unsatisfiable-pattern` and `sparkles lint --ontology FILE`. The rule
  reports patterns that need an instance of disjoint classes, contradict a domain or range,
  or use a literal where a resource is needed.
- `check_query` makes the same check against the classes and properties declared in the
  dataset. A finding about the whole pattern is an error unless the data disagrees, so Ask
  repairs such a draft before it runs.

### SHACL guards from OWL axioms

- Added `sparkles ontology guards` and `POST /$/ontology/{ds}/guards`. They compile domains,
  ranges, restrictions, cardinalities, functional properties and disjointness into
  closed-world SHACL shapes that a write guard takes, and list the axioms that no shape
  enforces with the reason.

### Locality modules

- Added `sparkles ontology module` and `POST /$/ontology/{ds}/module`. They extract the
  bottom, top or star locality module of a set of entities, which preserves every OWL 2 DL
  entailment over them. A module that passes a bound is refused and never cut.
- Added `sparkles ontology module --evaluate`, which measures how many entailments over a
  set of entities each module, a neighborhood and another retrieval slice keep.

### Conservativity checks for merges

- Added `chk:ConservativityCheck` to gate suites. It classifies a protected branch's
  ontology before and after a merge and reports each subsumption between existing classes,
  unsatisfiable class and type of an existing individual that the merge adds or loses. It
  applies to merge requests and vocabulary change requests alike.

### DESCRIBE callbacks and parallel LATERAL

- Added DESCRIBE callbacks to the libraries. Python queries take a callable as `describe`,
  Node.js queries take a function, and Rust has `CallbackHandler`. The callback returns a
  CONSTRUCT for each resource, which runs under the query's access rules, budgets and
  cancellation. A failure or a panic fails the query, and so does a nested operation on the
  same dataset in Python and Rust.
- A request can select a stored handler with `describe=query:NAME`, over HTTP, in the CLI
  and in Python. DESCRIBE queries from Python no longer fail when the dataset's
  setting names one.
- Handlers that an application added to Jena's `DescribeHandlerRegistry` before Sparkles
  started now run on Sparkles datasets too.
- Fixed a possible stack overflow in parallel `LATERAL` over a deeply nested group. Its
  workers now follow the caller's remote tier policy, and the grouping of the outer rows
  counts against the query's memory limit.
- Fixed a deadlock when a DESCRIBE callback in a write transaction waited for another thread
  that needed the writer lock. Such an operation is now refused with a retryable
  `WriterBusy`, and a historical read uses the latest published commit.
- Fixed in-memory replay states that stayed readable after their fence was released during a
  DESCRIBE callback, until the next commit. They are now settled when the transaction ends.
- A change of the full-text configuration that is refused during a DESCRIBE callback no longer
  cancels a running recovery of the index.
- Concurrent geometry index rebuilds that are refused no longer overwrite each other's
  `geo.json`, and a rebuild that waits behind a callback reports `building`.
- A DESCRIBE callback's text is charged for what the parser can build from it before it is
  parsed, so a short text can no longer allocate far more than the query's memory limit.
- DESCRIBE with several variables keeps the same resources under a triple limit whether it
  runs eagerly or streams.

### Reasoner memory

- `sparkles infer --full` peaks at about a fifth of its former memory on OWL2Bench(5) and
  three quarters on OWL2Bench(1). The commit sorts named-graph rows in 16 bytes and in
  bounded runs, and the command returns freed memory to the system at once.
- Fixed bulk commits that checked the free disk space at every step of decoding a term,
  which made a materialization of OWL2Bench(1) ten times slower.
- Materialization sorts the derived facts of large runs through entries of 8 bytes instead
  of 16 when their terms fit 32 bits, and keeps the ids of a closure as intervals instead
  of lists. Both lower the memory that a run needs while it indexes a large closure.
- Reasoning no longer refuses an input of more than 2,147,483,647 triples. One relation
  that a closure operator computes may hold up to 4,294,967,295 distinct edges.

### Merge gates in the CLI and C

- Added `sparkles branch gate get`, `set` and `runs`, which manage the gate suites of a
  protected branch and list its gated merges, on a local directory and on a server.
- Added `--gate-override-reason`, `--gate-override-check`, `--expect-source-id` and
  `--expect-target-id` to `sparkles merge`. A merge or dry run that its gate refuses now
  prints the verdict and exits with status 1, and a dry run used to exit with status 0.
- Added a C interface for merge gates to the native library of the JVM bindings, with the
  header `crates/sparkles-ffi/include/sparkles.h`.
- Refusals of `sparkles merge` now include their stable code, such as `head-moved`.
- Fixed `sparkles merge --server` with only one of `--expect-source` and
  `--expect-target`, which the server refused.
- Fixed remote dry runs of `merge`, `revert` and `cherry-pick`, which ignored options such
  as `--ff-only`, `--resolve`, `--exempt`, `--include-inferences` and the expected heads.
  They also refuse a commit message that the server would refuse.
- A remote merge of a missing branch now says so instead of reporting a missing dataset.
- Fixed gate overrides made through the language bindings, which recorded their principal
  as `<urn:x-sparkles:principal:embedded>` with angle brackets instead of the plain IRI.

### Job workers and maintained analyses

- The Python, Node.js and JVM jobs handles gained `claim`, `renew`, `publish`, `fail`,
  `resume` and `resolve_delivery` (`resolveDelivery` in Node.js and on the JVM), so an
  embedded program can run a worker for `quads` jobs. The C library reaches them through
  its generic dataset operation call.
- The Node.js jobs handle returns a job's `payload` exactly as it was submitted.
- Added `sparkles analysis` with `define`, `run`, `status`, `results` and `reconcile` for
  maintained analyses in a local database or on a server.

### Rust client administration and rate limits

- `sparkles-client` has typed calls for change feeds, clones, branch settings, merges,
  cherry-picks and reverts, text and entity search, text and vector indexes, reasoning,
  SHACL and ShEx validation, the write-time guard, dataset settings, quotas and
  compaction. The blocking client has the same calls, and `call_json` is unchanged.
- Added `ClientBuilder::rate_limit`. A `RateLimitPolicy` retries a `429` after its
  `Retry-After` under its own retry count and a cap on the total wait, and holds requests
  back while the server's `RateLimit` fields say they would be refused. It is off by
  default. With it a write is repeated after a refusal by the server's own limiter.
- A read with `no_retry()` or a one-shot body returns a `401` instead of refreshing its
  token and sending the request again.
- `run_stored` and `run_stored_with` follow the retry rules of a write, because the server
  runs stored updates through the same operation. They no longer repeat a run after a
  transport failure or an ambiguous `429`, `502`, `503` or `504`, and no longer refresh a
  token after a `401`.
- Fixed `BranchDeleteOptions::release_holds`, which panicked in debug builds because the
  client's operation table did not list its parameter.

### Progress of long-running operations

- Backups, restores, verifications, dumps, clones, compactions, snapshot rebases, index
  builds, reasoning runs, ontology classifications and profile checks, graph algorithms and
  view builds draw a progress bar on standard error when it is a terminal. Each of these
  commands takes `--quiet` (`-q`), which turns the bar off. Backup commands with `--server` and `dataset clone --server` draw the
  progress of the server's task.
- The `phase` and `estimatedRemainingMs` fields of `/$/tasks` are now set for every kind of
  task and not only for loads. The estimate is present while a task does counted work. A
  reasoning run, a view build and the computation of a graph algorithm have no known total
  and report their phase alone.
- Compactions, clones, dumps, full-text and spatial index builds and the writes of graph
  algorithms report the part of their work that is done, where they reported a few fixed
  steps or nothing before.
- The messages of backup, clone and algorithm tasks now have the form
  `uploading · 120 of 310 MB`, with the phase first. Clients that parsed the old texts need
  a change.
- The backup commands no longer print progress lines when standard error is not a
  terminal, and `algo run --write-graph` no longer prints a line per batch.
- `sparkles compact` hides its informational log messages on a terminal and with
  `--quiet`, unless `RUST_LOG` asks for them.
- A task started with `?branch=` now belongs to that branch. Its readers see it and its
  administrators cancel it, and callers whose grants cover only another branch no longer
  see it.
- An N-Quads backup that is cancelled or passes its deadline during its last writes no
  longer publishes its file.
- Ctrl-C now stops `backup restore --data` while the restore runs.
- Added `task::OperationTracker`, `Store::backup_controlled`, `progress::observed` and
  `build_progress` on the index handles to the Rust API.

### Load progress and predicted time remaining

- `sparkles load` shows a progress bar on a terminal with the phase, the number of quads
  and the predicted remaining time, and prints occasional lines when standard error is not
  a terminal. The new `--quiet` flag turns this off. On a terminal and with `--quiet`, the
  loader's own informational messages are hidden unless `RUST_LOG` asks for them.
- Graph Store writes and uploads whose load has not ended after one second appear in
  `/$/tasks` as `load` tasks, also while they wait for another writer. Tasks have the new optional fields `phase` and `estimatedRemainingMs`.
- The web console shows the percentage, the phase and the predicted remaining time of an
  upload while the server loads it, and in its task lists.
- A load of several files reports each file. `sparkles load` draws a bar for up to eight
  files above the bar of the load on a terminal and counts the rest, and its log lines count
  the files that are parsed. The `detail` of a `load` task has the new optional members
  `files`, `fileCount` and `filesDone`, with the name, state, bytes, quads and predicted
  remaining time of each file. The **Upload data** panel shows a bar for each file.
- `LoadProgress::files` holds a `task::LoadFile` for each source of a load. A load that
  fails because of one source makes a last report in which that source is `Failed`.
- Upload errors name a file by its last component, for Windows paths too, and with a `?` for
  each control or bidirectional formatting character. An upload in an unknown format no
  longer shows the server's temporary path. The new `task::display_name` gives this form.
- Added `WriteOptions::load_progress`, `task::LoadObserver`, `Store::load_with_control` and
  `Dataset::load_sources_with_control` to the Rust API. Code that builds `WriteOptions` with
  every field named must set the new field.

### Export controls and lookups in the bindings

- `dump`, `dumpToFile` and `queryToStream` in Node take `maxBytes`, which fails a longer
  output with `BudgetExceededError`. `dump` and `queryToStream` take `chunkBytes`, the size
  that their chunks grow to. An aborted or timed-out dump now stops inside the serializer.
- The chunks of `dump` in Node grow to 256 KiB, where they were 64 KiB. A dump stream can
  hold up to 768 KiB in the engine in place of 192 KiB.
- A Node result asks for its next batch as soon as the current one arrives, from the
  caller's second batch on.
- `match` in Node, `quads_for_pattern` in Python and `find` and `contains` on the JVM look
  common terms up without copying them, on a dataset in memory in Node and Python.
- Added `quads_by_ids` and `contains_by_ids` to `sparkles::embed` for patterns of term ids.

### Incremental views

- A long view-maintenance pass of one dataset no longer holds up the views of other
  datasets, which run their passes on their own threads until the shared workers are free.

### Join planning

- A filtered pattern with too many rows to sample is declined before any of its blocks are
  read, and no longer uses up the sampling budget of the patterns after it.

### Reasoning

- A SHACL or SPIN rule that reads `se:cacheLs` is evaluated in full on every run instead of
  being replayed from changes to the input graphs, which left its inferences stale.
- A demand session that runs out of memory while it collects the changes for a kept table
  gives back its proof columns before it derives the table afresh.

### Access log

- A streamed answer that times out and is then dropped by the client always logs the
  response's own status with `outcome=timeout`. It logged `499` when the drop came before
  the timer had reported the timeout.

### MCP authorization

- Deleting a protected branch whose directory is missing answers an MCP token without
  `sparkles:admin` with the scope challenge instead of `503`.
- The MCP read tools check the caller's `query` endpoint grant before they resolve
  `atCommit`, `at` or a cursor, so a refused caller learns nothing about past states.

### Incremental OWL 2 EL classification

- Editing a class axiom or class assertion with `ObjectHasSelf` in an OWL 2 EL ontology
  keeps the classes that the change cannot reach instead of saturating every class again.
- Adding or removing assertions over a property with a range updates the kept index in
  place.
- Removing axioms below a common superclass updates the kept taxonomy when few classes
  change their superclasses, however many classes the edit saturates again. The list of
  those classes takes four bytes for each class and a bit for each expression during the
  edit.
- Removing class axioms, links or disjointness from an OWL 2 EL ontology without individuals,
  keys or data follows the conclusions drawn from the removed axioms and saturates again the
  classes that held one. It used to saturate every class below a removed definition's
  superclass and every class with a link to one of those. The edit can still saturate a class
  whose superclasses do not change, since it also drops a conclusion that another axiom
  supports unless told superclasses alone give it. While it runs, the edit holds up to four
  bits for each expression and about eight bytes for each class, with a queue of dropped
  conclusions and the told ancestors of the classes it visits, which grow with what the
  removal reaches. All of it counts against the memory limit.

### Batched membership tests

- `Dataset.contains_all` in Rust and Python, `containsAll` on the JVM and `hasAll` in Node
  look a batch of 16 or more known quads up in the order of the index, so each index block
  is read once for the batch. Answers keep the caller's order. The call holds about 80
  bytes for each quad while it runs.
- Added `Snapshot::contains_all` and `Snapshot::contains_all_checked` to the Rust engine
  for batches of term ids. The second takes a check that can stop the call.

### Write previews in the console and the remote CLI

- Added **Preview** to the Query page's updates and to the **Upload data** panel. It shows
  the changes, inferences and shape results of the write, and **Commit** makes it only
  while the branch is still at the previewed head.
- The **Upload data** panel accepts an RDF Patch (`.rdfp` or `.trp`).
- `sparkles load --dry-run`, `sparkles patch --dry-run` and `sparkles infer --dry-run` work
  with `--server`. They send nothing to a server that does not advertise previews of the
  write.
- `POST /$/reason/{ds}?dryRun=true` previews a materialization. It stops with its request,
  also while it waits for another write, and `maxMemory` bounds the resolution of its
  imports and its derivation.
- The Rust client checks the server's API description before every dry run, and refuses the
  call when the server does not advertise it. Such a server would have committed the write.
- A materialization reads its `owl:imports` statements without collecting them first, and
  can be cancelled while it does. It fails when the index holding them or an imported
  graph cannot be read, where it skipped the imports before. Inferences computed
  without a materialization and the parity check fail in the same way.
- The dry run of an RDF Patch that ends in `TA` answers with a `no-change` preview and the
  result of its preconditions. It answered with the receipt of an aborted patch.
- A read-only server started with `--allow-dry-runs` previews stored updates.
- RDF Patches now evaluate `If-Match` and `If-None-Match`, and SPARQL updates evaluate
  `If-None-Match`. A stored update checks `If-Match` together with `ifHead`. Every
  write with one of these conditions, or with a patch's `expect`, also refuses a branch
  that was renamed or replaced before it commits. The `prev` header of an RDF Patch by
  itself checks only the head.
- A protected branch refuses an RDF Patch that changes only prefixes, and the preview of a
  conditional write reports the refusal of its prefixes.
- The prefix rows of an RDF Patch, and the prefixes of a conditional Graph Store `PUT`, are
  published together with the write's commit.

### Named index formats and the `partitioned` default

- The index formats are named `flat`, `partitioned` and `lsm`. `meta.json` still records
  them as `format_version` 5, 6 and 7.
- New persistent datasets build their first index in the `partitioned` format, with
  partitioned vocabularies and quad orders. Builds that do not know dataset Reader 15
  refuse such a dataset. Existing `flat` datasets stay readable and keep their format.
- New `partitioned` datasets without named graphs no longer store the GSPO order, which
  repeats SPO. The synthetic 10.5M-triple index is 14.85% smaller than in the `flat` format.
  Such datasets need dataset Reader 19. The new default does not convert existing
  `partitioned` datasets, the first compaction after a named graph appears is a full one,
  and `SPARKLES_FORMAT6_DEFAULT_GSPO=0` stores GSPO in new datasets.
- Added `SPARKLES_INDEX_FORMAT` and `BuildOptions::index_format`, which select the format
  of a new dataset by name. The numbers 5, 6 and 7 are aliases. `lsm` remains opt-in on
  Unix and applies to the whole process.
- An ordinary compaction of a `partitioned` dataset now stays `partitioned`. It previously
  wrote `flat` unless the caller asked for the conversion again.
- Partial compaction of `partitioned` datasets now runs within a server's memory pool. It
  falls back to a full build when its working set exceeds the build-memory limit.
- `serve --prewarm` records and restores the decoded blocks of `partitioned` datasets. Their
  lists previously named only file pages.
- Bulk loads into a populated `partitioned` dataset block other writers until they finish.
  [Storage guide](docs/storage/README.md#storage-and-indexes)

### Demo datasets

- Added **Load a demo dataset** to the web console's Datasets page. It loads one of four
  small datasets, for service operations, document question answering, a biomedical
  ontology or a geospatial network, and opens starter queries on it. Adding to or
  replacing the data of an existing dataset asks for confirmation first, and is refused if
  that dataset changed after it was shown.

### Stored mappings and templates

- **Task handoff for graph-limited callers.** A stored mapping run by a caller whose
  grants cover only some graphs returns a cancellable task after ten seconds. The caller
  that started a run can follow and cancel that task and sees no other task of the branch.
  A run publishes nothing when its branch is renamed or the access policy changes after the
  server accepted it.
- **Branches share stored mappings.** A run with `?branch=NAME` finds the mappings of the
  dataset and writes to that branch. It previously answered `404`.
- **Template lookups keep blank nodes.** A blank node that a CONSTRUCT template reads with
  a lookup stays the stored node in uploads, Graph Store table bodies and `sparkles load
  --lookup`, as in stored mapping runs. Each input file still has its own blank nodes, and
  Python's `Dataset.load` takes `lookup=True`. A Graph Store `DELETE` with `lookup=true`
  removes triples that name stored blank nodes.
- **Every SPARQL 1.1 function in function maps.** RML and YARRRML function maps gain `IRI`,
  `URI`, `BNODE`, `RAND`, `NOW`, `UUID` and `STRUUID` under `urn:x-sparkles:fn:`. `BNODE`
  is scoped to the row, and `NOW` is fixed for the run. A YARRRML subject keeps its `type`
  when the key comes after `function`.

### Release board

- Added a **Release board** to the web console, opened from the merge page. It shows which
  stored answers a merge changes or a gate blocks, lists the changed rows with related
  statements, and compares the old and new locks of vocabulary upgrade proposals.

### Source withdrawal explorer

- Added **Preview withdrawal** to the web UI for cited sources, named graphs and claims.
  It lists dependent facts, inferences and registered answers as lost, surviving or
  unknown, and withdraws a source or graph after consent while the previewed commit is
  still the head of the branch. Claims are previewed only.

### Citation and retrieval drill-down

- A cited sentence in Ask, the Query page's answers and GraphRAG global answers opens its
  provenance in the web console, from the sentence through the fact, passage and source to
  the commit. Each finding of a community report has the same view.
- Answers and community reports carry a **Stale** badge once the graph has changed after
  the commit they were read or built from.
- Hits in Similar, Text search and Recall show their text rank, vector rank, graph filter
  and fused rank, and name the signals that were not used or not reported.
- `POST /{ds}/recall` reads the branch the request chose, so the web console shows memory
  and the passages behind an answer on any branch the caller may read. The answer names a
  branch other than `main` in `Sparkles-Branch` and `Sparkles-Branch-Id`.
- The JSON form of `recall` gives each entity a search found its `textRank` and
  `vectorRank`, and `search` names the searches that ran. `community_reports` and global
  answers do the same for reports, and also give the `sourceCommit` each report was built
  from.

### Console replication and storage pages

- Added **Admin > Replication** to the web console, with a dataset's role, lag, last
  contact and known replicas, and confirmed pause, resume, reseed, promote and demote
  actions.
- Added **Admin > Storage**, with a dataset's disk use, quota, compaction progress, index
  generations and bytes per branch. Both pages tell a failed, refused or unsupported read
  apart from an empty one.

### Scrubbing through meaning

- Added **Scrub** to the History panel. It moves the time slider over a branch and shows
  what each commit changed in the class hierarchy, the entailments and the SHACL results,
  with explicit stale, unavailable and unsupported states. Commits that changed the
  ontology, rules or shapes are marked on the slider, in the list and in the commit
  graph.

### Visual query builder

- **More of SPARQL on the Pattern canvas (`101`).** The query page's Pattern pane draws and
  edits `UNION` and nested groups, `GRAPH`, inline `VALUES` of one variable, `MINUS` and
  `FILTER NOT EXISTS`, which were locked blocks. An edge moves into or out of a group from
  its panel, and a group's handle adds edges and branches. **Build a query** on a class of
  the Explore overview opens the pane on the instances of that class.
  [Usage](docs/USAGE.md#the-pattern-pane)

### Security and durability fixes

- **Credentials and sessions.** `POST /$/auth/logout` answers `500` when the session store
  cannot be written, and a session removal that failed to persist is written again by the
  next store write. `sparkles auth logout` and `auth status` use the saved login's token
  and not `SPARKLES_TOKEN`. `rsparql` and `rupdate` apply the plain HTTP refusal to
  credentials in the `--service` URL and no longer print them in errors.
- **Access control.** GraphQL drafts leave out the write guard's shapes for a caller that
  may not read all its shapes graphs, an unreadable input graph of the ontology routes
  gives the warning of a missing one, and `describe: true` on `/{ds}/sparql/explain` no
  longer calls a model provider for a dataset that has not enabled it. The same holds for
  `useServerModel: true` of the MCP tool `explain_query`.
- **Input limits.** JSONPath filters in mappings nest at most 64 levels, and long `||` and
  `&&` chains no longer use stack in proportion to their length.
- **RDF/XML entities.** The entities that an RDF/XML document declares expand within a
  budget in the server, the CLI and every binding. A document may declare 1,024 entities
  of at most 16 KiB each, nested at most 8 levels, and expansions beyond short values may
  add at most 1 MiB. A small document could ask for gigabytes of memory before. Entities
  that stand for namespaces can be used any number of times.
- **Stored data.** Retention deletes a session graph only while it is as it was judged,
  on `main` or on the review branch that holds the caller's updates,
  `GraphView::clear` refuses the union graph, and turning RDFS on read off flushes the
  directory. Writing one ingest profile keeps siblings that do not parse,
  `infer --query-default` refuses to replace a setting it cannot read,
  `memory brief --write` keeps existing files that are not UTF-8, the SHACLC writer
  reports literals with a base direction as not compact, and a Claude Code project search
  that stops early no longer retracts imported memory.
- **OCR startup.** `--onnxruntime-lib` no longer writes `ORT_DYLIB_PATH` into the server's
  environment while other threads may read it. The conversion child gets the variable in its
  own environment, and `--convert-in-process` loads the library from its path. A library
  that fails to load in the server's process is refused until a restart, where a second
  attempt used to read uninitialized memory in the ONNX Runtime bindings.

### Read receipts

- **Read receipts on queries and Graph Store reads (part of C35 Phase 2).** With
  `receipt=true`, SPARQL queries, stored-query runs and Graph Store reads say which
  commit, evidence and reasoning an answer came from, whether it is whole and which limits
  applied. Sparkles JSON carries the receipt as `meta.readReceipt`, and other formats use
  the `Sparkles-Read-Receipt` header. A streamed answer has no header when its end could
  still change the receipt.
- Added `sparkles query --receipt` for remote queries, `read_receipt` options and
  `ResponseMeta::read_receipt` in the Rust client, and a badge on the web UI's query page
  that opens, copies and downloads the receipt.
- The `Sparkles-Inferences` header of a caller with a restricted grant no longer counts
  commits, and a caller who may not read the inferred graph gets no header. The plan's
  reasons under `reasoning=auto` and the ontology routes' `inferences` leave out the same
  details. A query whose `FROM` clause or protocol dataset leaves the inferences out no
  longer has the header, and neither does one whose caller sees no inferred triple. A
  query that names the inferred graph now has it under `reasoning=false` too. A past state
  that `reasoning=auto` read as stale has the value `unknown` once a later run replaced
  the record.
- **Read receipt envelope version 1 (C35 Phase 1).** Added `sparkles::read_receipt`, the
  OpenAPI schemas `ReadReceiptV1`, `EffectiveReasoning` and `ReadCaps` with their
  TypeScript client types, and the web UI's shared receipt reader and read states.

### Data quality history

- **A record of validation results per commit (items 31 and 120).** SHACL and ShEx write
  guards record the results that each validated commit introduced and resolved, and
  `GET /$/validation/{ds}/timeline` and `/results` read them with the introducing commits.
  `POST …/backfill` validates past commits as a task, and `POST …/introduced` finds the
  commit that introduced an older result. The dataset page has a Quality card, and
  Explore's validation overlay reads the head from the record through `focus=` instead of
  validating. Results found after commits that were not validated carry the range they were
  introduced in and `exact: false`.
- **Compatibility.** The record is on by default and `"record": false` turns it off. The
  first validated write after the upgrade runs one full validation. Older builds refuse to
  restore backups that hold the new `validation-log-*.jsonl` and
  `validation-backfill-*.jsonl` files, and refuse a configuration with `record: false`.
  A restore refuses a record in a format it does not know.
  `sparkles_shacl::guard::ValidationConfig` and `sparkles_shex::guard::ShexValidationConfig`
  have a new public field `record`.

### Shape-driven forms

- **Values of complex paths (`613`).** Forms list the values of sequence, alternative and
  repeated paths and edit each one that a single triple holds, including the blank-node
  children of `sh:node` fields. Values gain `reason` and fields gain `addable`, and a new
  value takes the place of a removed one where the path ends at several nodes.
- **Data-reading targets and queries in form checks (`615`).** Form models and checks
  evaluate target expressions and `sh:targetWhere` filters that read the data within the
  discovery allowance, and follow SHACL-SPARQL dependencies through joins and the
  list and container property functions. Other computed predicates validate the actual
  targets of their shape. A check of such shapes is refused only when it needs more than
  the allowance.

### Checks of the SROIQ(D) tableau

- **A wrong "consistent" is fixed.** With an at-most restriction over a compound class at an
  individual that an endless chain of elements refers to, the tableau could accept a graph
  that has no model, and the classifier then reported a consistent and complete answer. The
  tableau now decides the class at every such neighbour.
- **Each completed graph is read as a model before it counts.** A graph that fails the check
  makes the search go on under a stricter blocking condition or decline. The
  [specification](docs/specs/F24-owl-classification/SPEC.md#the-module-tableau-and-its-checks)
  describes the conditions and the tests that compare them.
- **The merge, at-most and choose rules charge memory before they allocate**, and their
  scans poll the deadline and the cancellation.

### Storage formats, Core Horn, Windows and workspace hygiene

- **Opt-in Format 6 and Format 7 storage formats (`W3-O1b`, Readers 18–20).** Added
  versioned `BP01` BP128 column compression (`bp128-columns`, Reader 18) with bounded
  frame validation across generation publication and compaction, opt-in Format 6 virtual
  GSPO for default-graph-only stores (`default-gspo-v1`, Reader 19), and Unix-only opt-in
  Format 7 immutable LSM delta runs with single-copy canonical `Delta` storage
  (`delta-runs-v1`, Reader 20), alongside compaction key admission, directory metadata
  charging, cold recipe scratch bounds and front-coded key pre-reservation.
- **Core Horn classification (Rounds 1–2).** Added `u32` positional role-shape masks for
  mixed R3/R4 holder blocks, parallel definition projection reconstruction and saturation
  teardown with exact-length fallible intersection vectors, parallel physical index
  posting builds, budgeted live-role bitmaps with inline spawn fallback, stagnant-tail
  early settlement, compact private marking, an integer locality cursor, small-remainder
  handoff before root-alternate rebuilds, parallel Horn continuation rebasing with frozen
  context accounting, and in-place ranked witness compaction with reserve-only buffer
  charging.
- **Typed Arrow export in Python.** The Arrow stream of `QuerySolutions` now has native
  integer, floating-point, decimal, boolean, date, timestamp and string columns,
  dictionary-encoded IRIs, and dictionary-encoded N-Triples terms for every column that
  has no exact native type. It gave `large_string` columns of N-Triples text before, which
  `QuerySolutions.arrow("ntriples")` still does.
  [Arrow export](docs/USAGE.md#arrow-export)
- **Windows portability, residency unload and CI.** Fixed Windows delete-lock handling,
  retired-generation directory reclamation, pager/compaction/bulk retry semantics,
  caller-visible disk reserve checks and branch residency unload races, and wired the
  `windows-storage` storage, catalog and backup job into `.github/workflows/ci.yml`.
- **Unreadable logs of other generations.** Opening a dataset no longer takes a generation
  log that it cannot read for one without commits, or trusts a log whose commit numbers are
  not consecutive, either of which could remove a complete generation. A newer generation is set aside, and an older one whose commits the catalog
  does not record makes the open fail.
- **Pre-`0.1.0` binding and workspace hygiene.** Reused shared export publish and close
  helpers across bindings, mirrored lints, consolidated workspace dependency pins, added
  crate repository metadata, pruned unused dependencies, removed the legacy incremental
  shim and cleaned up `ReasonOptions` docs and `Debug` formatting.
- **Replication stream continuity and ordered-stream groundwork (F10 Phase 2b-0).** A
  replica now refuses a format 1 data or bulk record whose `streamPos` skips a position or
  whose branch is not main, and `Store::apply_replicated` positions new commits after a
  cursor that settings records have moved. Added the format 2 record codec with
  `term-start`, the family commit sequencer, the `family.log` journal, the version 4 WAL
  transaction codec, the recovery of a family's order and a placement for every registered
  file. A new replica no longer takes over the validation record of its primary or of the
  backup it starts from, while backups still keep it. No store selects the new formats, and
  this release refuses dataset reader 22 and `wal.log` version 4.

### Query page

- **Plan-to-pattern profiler (U04).** Hovering over, focusing or selecting a plan operator
  marks its patterns in the SPARQL editor and the Pattern pane, and the caret or an edge
  selects the operator. A strip under the plan shows estimates beside measured rows, time
  and memory with measured, partial, estimate-only, unavailable and stale states. The
  arrow keys walk the plan tree.

### Parser, decoder and serializer fixes

- **Nesting limits.** ShExC schemas nested deeper than 128 levels, and SPARQL object lists
  that repeat a property path past the algebra limit of 1024 levels, are refused with a
  `400`. Both overflowed the stack and aborted the server.
- **RDF Thrift and RDF Protobuf.** A `valDecimal` with a scale outside ±1000 is refused
  instead of allocating a digit per unit of the scale. The entries of a skipped Thrift map
  of booleans are read, so a declared count cannot keep the reader busy without input, and
  a Thrift field id outside 16 bits is an error.
- **`SERVICE` arithmetic.** The query text sent to a remote endpoint keeps the grouping of
  arithmetic, so `(?v + 1) * 2` is no longer sent as `?v + 1 * 2`.

### Notifications

- **Schema bounds and the last two events (`785`, spec C21).** The OpenAPI schema of the
  `notifications` settings bounds tags, recipients, addresses and channels as the server
  does, and its `repeatEvery` pattern agrees with the server's duration parser. A backup
  policy without a success raises `backup.overdue` once it is past two scheduled
  instants since it was enabled. The new event `repository.refresh.failed` reports a
  backup repository whose background refresh keeps failing, for each dataset that sets
  `refresh.notifyAfterFailures` in the new `backup` settings kind.

### Query execution

- `MINUS`, `FILTER [NOT] EXISTS` and semi or anti joins on one shared variable hold only
  the set of the right side's keys when they hash, and no longer the rows of each key.
  They need less memory and spill later under a budget. The `keyset_filter` switch turns
  this off.
- `FILTER` conjuncts that term ids decide run before the others and read no terms. They
  now include equality of two variables of which one holds only IRIs and blank nodes, and
  equality with a constant string.
- A `LIMIT` of a few rows over an inner join of two large inputs reads both inputs a few
  rows at a time in a query that cannot spill, as `LIMIT 1` and `ASK` did, when the
  estimates say that short prefixes hold enough rows and the memory budget has room. Such
  a join now also bounds the rows it holds of its larger input, so a long search needs
  less memory.

### Agent memory reads

- **Limits that hid facts.** The review inbox, consolidation, retention and the count of
  open items select agent graphs in the query, so reviewed graphs no longer use up their
  graph limit. `list_sources` applies `needsExtraction` and the brief its project before
  their limits. The scans, the review of a branch and the brief report a cut read as
  `truncated`, and retention keeps a graph whose facts it could not read in full.
- **Facts without a reifier.** The inbox, the count of open items, consolidation and
  retention read the facts that no reifier describes, which a filter had hidden. Retention
  also keeps a graph for an unreviewed fact whose object is a triple term or whose reifiers
  are all invalidated. Every line of a brief counts toward `maxChars`,
  so a long scope is cut and review lines that do not fit are left out.
- **Writes from a cut plan.** `mode: "replace"` with more than 10,000 old values,
  `retractStale` with more citations than it reads and a relink of more than 10,000
  triples are refused with `422` (`too-many-values`, `too-many-citations` and
  `too-many-triples`) instead of changing a part. A plan with more than 10,000 live
  reifiers is refused with `too-many-reifiers`, and a relink counts a triple that names
  the entity twice once. What these operations keep between their queries counts against
  the query memory limit and the server's memory pool, and stops with a cancelled call.
- **Blank nodes and triple terms.** `recall`, the inbox and the review of a branch look up
  every fact they return, including those with a blank node or a triple term, by its
  stored terms. Relinking, `retractStale` and re-anchoring write the stored blank node
  instead of failing or minting another one. The guard signal of a fact with a blank node
  is `unchecked`.

### Damaged and crafted files

- **Text dictionaries.** Loading a compiled `.sdict` file checks the size of its
  connection matrix, the number of its character categories and every node of its word
  index, so a crafted file is refused instead of causing a panic or a large allocation.
- **Korean compounds.** A compound whose dictionary entry lists more parts than the word
  covers no longer gives empty tokens, and no longer causes a panic at the end of a text.
  An index with such tokens drops them when it is rebuilt.
- **Datum grids.** An NTv2 or `.lla` grid whose header declares more subgrids or nodes
  than the file can hold is refused before memory is allocated for them.
- **`sparkles check`.** A block offset or first key length near the 64-bit limit is
  reported as damage instead of stopping the check with a panic.
- **Decimals in Thrift results.** `parse_sparql_thrift_borrowed` reads a cell that holds a
  decimal in Jena's value encoding, as `parse_sparql_thrift_owned` does. It refused such a
  cell, or left the decimal out when the cell held another field too.
- **Numbers in RDF Thrift, RDF Protobuf and Thrift results.** A variable-length integer with
  more than 64 bits is refused instead of losing its high bits, and so is a decimal scale
  that does not fit 32 bits. A decimal zero with a negative scale reads as `0`.
- **Delta vocabulary.** A `delta.vocab` file cut inside the reserved bytes of its header
  reads as empty, as any other torn header does, instead of stopping `sparkles check` with
  a panic.

### Failed writes, API descriptions and RDF names

- A role change, promotion or lineage adoption whose `replication.json` write fails
  leaves the replication state unchanged. A later write or restart no longer completes
  it. When the file was replaced but its directory could not be synced, the dataset
  refuses writes and further role changes until it is reopened.
- After a back-channel logout that could not be saved, the server accepts the same logout
  token again and saves the logout. Refreshed session groups that could not be saved are
  saved by the next request that asserts them, so a restart no longer restores the old
  groups.
- The OpenAPI description lists the `community` model role, the `notifications` and
  `connections` server settings kinds and the `quota` reason of a waiting compaction. It
  no longer offers `merged` as a status that `PATCH` can set on a change request.
- The Rust client accepts `no_cache`, `max_result_mb` and `describe` on GET queries and
  `release_holds` on branch deletion in builds with debug assertions.
- Shape maps read prefixed names as ShExC does, including an escaped final `.` and
  prefixes such as `a.b:` and `true.x:`. The ShExC writer uses a prefixed name only when
  ShExC can read it back.
- The text output of `sparkles query --live` prints triple terms, base directions and
  escaped control characters in N-Triples form.

### Round trips of printed mappings, schemas and updates

- **`map convert`** keeps CSV dialects, the JSON Lines and Parquet formulations and each
  `rml:baseIRI`, and refuses a mapping that the target language cannot say.
- **ShEx numeric bounds** keep their exact value in every syntax, and `Schema::to_shexj` now
  fails for a value that no JSON number holds. The standard ShExJ and ShExR forms can turn a
  double such as `1.5e3` into a decimal or an integer, which compares differently. The new
  `Schema::to_shexj_exact` refuses such a bound, and `Schema::to_shexr_turtle_exact` keeps it
  a double. `shex parse` writes these exact forms, and the write guard stores a schema that
  exact ShExJ refuses as ShExC.
- **CSV templates** make the row's variables visible to `LET`, `UNFOLD`, `LATERAL`,
  `SEMIJOIN` and `ANTIJOIN`, and refuse `SERVICE` inside `LATERAL` and `EXISTS`. A `BIND`
  or `FILTER` inside a nested group at the start of the WHERE clause no longer sees the
  row, as SPARQL's scoping of a leading `VALUES` block requires, and a template that binds
  the variable of a column again is refused.
- **Reasoning** covers the patterns of an `EXISTS` in `ORDER BY`, aggregate and `FOLD`
  expressions.

### GraphRAG report configurations

- **Reports for distinct audiences (item 100, Phase 1).** The `graphrag` settings can hold
  named report configurations, each with its own principal, projection, guarded reports
  graph, build state and review history, and an explicit `defaultConfiguration`. All of
  them share the dataset's daily token budget. The `/$/graphrag/{ds}` routes take
  `?config=NAME`, `sparkles graphrag` takes `--config`, and `sparkles graphrag migrate`
  names the configuration of an existing dataset without a model call.
- **Owned reports graphs.** A reports graph records the configuration that wrote it, and a
  settings change that would show its reports as another configuration's is refused with
  `409 report-graph-conflict`.
- **Changed language.** A GraphRAG refresh now rewrites reports whose text is in another
  language than the settings name, where it kept them before.
- **Shared footprints.** Removing a report's unused disclosure footprint keeps it while
  another reports graph uses the same one.
- **Format.** `graphrag.json` advances to format 2 for named configurations, the GraphRAG
  build state to version 4 for a named configuration, and the GraphRAG ledger to version 2
  once a configuration other than `default` has a charge. Datasets with a single
  configuration keep writing the earlier versions. Older releases refuse the new ones.

### Performance recovery

- **Persistent map (`1246`).** `PMap` keeps each node in one allocation, finds and inserts an
  entry in one descent, checks sharing without atomic writes and builds from sorted entries
  bottom-up. Predicate commits and random inserts now measure faster than `imbl` 7.0.2.
- **Perf Recovery #1 (`271186f95`).** Settled spill frame credit before `ORDER BY`
  expression evaluation, derived direct probe bounds from fixed star and key prefixes,
  added single-ID group probes and per-chunk integer tag extrema, covered vocabulary
  scratch and decoding under the live spill frame, inlined dense vocabulary rank checks
  with single checked point-offset validation, and skipped consecutive duplicate
  disclosure links in pinned guard scans.

### SPARQL hang and panic fixes

- **Query planning, `afn:bnode` and explanations.** Fixed planning that never ended when an
  `OPTIONAL` gave an ARQ property function a list whose cells refer to themselves, a panic
  in `afn:bnode()` without an argument, which is now an expression error, and a panic in
  plan explanations whose text has a multi-byte character shortly after a `?`.

### Reasoning previews

- **Incremental entailment diffs (F18 §5.2).** Entailment diffs and write previews with
  `entailments=true` maintain a fresh base materialization over the change in a private
  overlay instead of deriving both closures. The stored base closure is reused when only
  the second state needs a full run, and programs with generated terms or `noValue` keep
  the two-closure comparison.
- **Shorter writer lock in previews.** A preview that retains its candidate state records
  its changes under the writer lock and builds the state after releasing it, over the
  shared base index, instead of copying the whole store under the lock.
- **Saved generalized facts.** An incremental run that starts from the saved state of a
  dataset, such as the first one after a restart, now matches generalized facts whose
  terms are inline literals or blank nodes. It could previously keep an inference that
  had lost its support or miss a new one. A full run repairs an affected materialization.

### Pre-v1 simplification

- **Core execution and memory (`S1`–`S3`).** Enabled automatic streaming cursors to
  apply initial bindings directly instead of forcing eager execution, unified eager
  `SERVICE` decoding onto the streaming cursor reader, scaled default `StoreOptions`,
  `BuildOptions` and server/CLI memory caps from host and cgroup headroom, tightened
  default `OutboundPolicy` response and query limits to `32 MiB` / `128 MiB`, bounded
  default `views_memory`, cut `ValidateOptions` over to `cancel`, removed legacy v1/v2
  text entity shims and removed eight undocumented OWL classifier environment toggles.
- **Bindings and crate boundaries (`S4`–`S6`).** Extracted transport-free
  `sparkles::agent_memory::AgentMemory` into `sparkles` (decoupling `sparkles-py` and
  `sparkles-node` from `sparkles-mcp`), introduced canonical
  `sparkles::error_class::ErrorCategory` and shared `crates/sparkles-binding-support`
  helpers, moved Python `PyTransaction` onto `TxnWorker`, and completed full 26-handle
  `sparkles.aio` parity by adding the final nine async handles (`graph`, `forms`,
  `agent_memory`, `evidence`, `ontology`, `jobs`, `gate`, `views`, and `graphql`).
  Superseded CLI flags, legacy subcommands and duplicate pre-C19 `PUT` settings routes
  were removed (listed under [Compatibility](#compatibility)).

### Wave F

- **Callback panic containment (`1212`).** A panic in a registered Rust scalar, aggregate
  or property function fails the query with an execution error even when the destructor of
  the panic payload also panics. Such a payload previously unwound out of the query.
- **Consequence drawer.** Added one drawer over merge and editor write previews with the
  exact facts, gained and lost inferences with their proofs, shape-result changes, and
  removed supports. Stale, capped, failed and unsupported previews say so instead of
  showing an empty result.
- **Bindings and MCP parity (`F1`, `F7` Part 2).** Added view and live-query controls
  across MCP, Python, Node.js and JVM, Python and Node.js kept-classification selectors,
  Python mapping cancellation and timeouts, durable job read/submit/cancel and gate
  controls across bindings and MCP, query-time reasoning settings across bindings,
  `sparkles queries --server`, shared transaction snapshot statistics across Python,
  Node.js and JVM, `sparkles.aio` bulk load/patch/clone/backup operations, and
  cross-platform binding workflows for Linux, macOS and Windows on x64 and arm64.
- **Server, SERVICE, cloning, history, previews and tabular imports (`F2` Part 2).**
  Added the `SERVICE` cache admin route, host-scoped Prometheus metrics and
  `imports=fetch` cancellation, preserved paused views, write-time validation and stored
  queries in in-memory clones, added local `load`/`patch`/`infer` previews and general
  `If-Match` commit preconditions for SPARQL Update, added remote branch relinking and
  archive clone transfers, ran `GET /$/export/{ds}` as a cancellable `export` task that
  takes a `timeout`, shares a remote clone's deadline and has eight slots of its own per
  server, made archive uploads cancellable, restored snapshot text indexes from
  history-enabled backups, and added CSVW `strict` and `warn` error modes.
- **Graphalytics reference harness and `algo:` completion (`8`).** Extended the
  Graphalytics reference adapter and native runner to CDLP, LCC and weighted SSSP, so all
  six algorithms are compared through `SERVICE algo:` on both example graphs, and added
  query editor completion of graph algorithms, their parameters, outputs and values.
- **Fuseki and Jena integration (`F2`, item 76).** `POST /$/datasets` reads service
  descriptions with text, GeoSPARQL and inference datasets and `ja:data`, loads as a task
  and reports a `?dryRun=true`. ARQ fallback on the JVM runs basic graph patterns natively
  over named and union graphs and joins them with earlier solutions in chunks. The Jena
  client checks also run against Fuseki over an embedded Sparkles dataset.
- **History extensions (`52`).** Added `SERVICE hist:periods`, `/{ds}/history?periods=true`
  and `sparkles history --periods` for the commits during which each quad held, point-in-time
  reads of expired commits rebuilt from the change log with `reconstructableFromLog`,
  change feeds of one graph with `/{ds}/changes?graph=`, and a settings history at
  `/$/settings/{ds}/history`. A commit that answered `410` after a compaction can now be
  read when the change log records every commit after it.
- **Release gate replay and UI screenshots (`F8`, `F9` Part 1).** Added functional
  multi-dataset catalog recovery replay (`restore.py`) verifying branches, pinned C25
  evidence, paused C26 jobs, search indexes and changed grants alongside Demo 2.1 and
  Demo 2.4 functional replays, and refreshed all 77 pinned Web UI gallery screenshots.
- Server candidates include six native archives, separate debug symbols,
  checksums and two multi-architecture images. The release workflow signs build
  provenance, publishes the images and Helm chart and prepares a draft release.
- Server and CLI HTTP clients, including OTLP HTTP and S3, use bundled Mozilla
  roots when the default Linux trust store is absent or empty. Explicit CA paths
  disable the fallback even when they are broken.
- RDFS on read covers repeated type and negated paths, Graph Store exports
  and DESCRIBE. Materialization accepts Jena ontology policies, skipped
  imports and a configurable traversal limit. The dataset panel preserves
  both import settings. Graph Store checks read access and export licences
  for the schema graph.
- Ontology review compares classified commits across branches under both
  sets of grants. A head update preserves the selected commits.
- Workbench frames display supports beyond 256 axioms and report server
  byte limits and timeouts.
- The server sizes automatic caches and query memory from Linux cgroup v1
  and v2 headroom and reports current headroom alongside startup sizing.
- Version 1 deployments accept server limits and locks. Text administration
  checks file versions, and the migration guide covers text, spatial and
  named vector configurations separately.
- OpenAPI describes `Sparkles-Write-Source` and retryable write backpressure.
  A malformed identifier returns `400` even when the query pool is busy.
- Native Graphalytics tests compare BFS, WCC, PageRank, CDLP, LCC and SSSP
  against the pinned directed and undirected examples.
- **`SERVICE` responses with a late head (`1125`).** Streaming queries emit the rows of a
  SPARQL JSON response whose results come before its head as they arrive, holding one
  solution at a time. A response that is cut short, or whose head does not declare a bound
  variable, fails the query after those rows. `SERVICE SILENT` still buffers its answer.
- **Stalled `SERVICE` and import downloads (`1341`).** A request that fails a parallel
  `loop:` wave interrupts the stalled requests beside it. A deadline or cancellation under
  `SERVICE SILENT` loops now fails the query instead of giving empty rows. Import fetches,
  refreshes and `LOAD` observe the write's own cancellation and deadline during a stalled
  transfer, and report a stopped transfer as a cancellation or a timeout.
- Fuseki assembler requests and startup configuration share endpoint aliases and write
  checks.
- Mapping sources keep JSON numeric spellings and compare numbers exactly in
  JSONPath filters. Function maps gain 25 SPARQL names, bringing the total to
  45 SPARQL names and 73 names overall. `ISURI` is an alias of `ISIRI`.
- Stored template runs preserve lookup blank nodes and use sorted runs for
  replacement. Long writes return a task to callers with full branch access.
  Administrators of the selected branch can cancel the task.
- The dataset page manages views, streams live results, cancels running queries
  and manages durable jobs and deliveries. Administrators can configure inference
  inputs, imports, RDFS on read, branch gates and combined SHACL and ShEx guards.
- Forms check node alternatives and commit preconditions, preserve read-only
  blank graph values and save changes together. Fix previews check the selected
  focus node. Merge overrides name the blocking checks and both branch heads.
- Query helpers retain reasoning settings and result rows link to explanations.
  Explore selects branches and counts short date spans by month. Page commands
  share keyboard bindings with the command palette.
- The Ontology Workbench converts Manchester documents, previews graph
  refactorings, compares classified commits and diagrams declared relationships
  with observed counts. Review also runs an external DL adapter or requests
  a checked native support for an axiom (457).
- Workbench and Browse use branch grants, catalog reservations and ranked
  entity search. The editors page concept trees, resolve mapping labels
  across datasets and expose indirect axiom changes in history. Browse adds
  structured OWL and collection fields and opens the OWL mapping on entry
  to edit mode.
- Git sync supports exclusive per-dataset repository roots, limits new webhook
  deliveries per remote and keeps the newest queued delivery for each ref.
  Imports compare graphs incrementally, and fast-forward checks fold repeated
  changes by key. Clones and restores can start tracking with an empty Git
  base. Remote configuration remains local to the deployment (1601–1604).
- ROBOT-compatible ontology chains read server datasets with assertions. An
  optional `--write-back` applies the final axiom difference in a single
  conditional edit (685).

### Wave E

All twelve Wave E implementation workstreams (`E1` Part 1 through `E12`) have
landed on `main`. Quiet Intel timing confirmations for `E1` Part 2 (`700`,
`996`, `40`, `88`, `91`, `1246`, `600`, `448`, `170` and core benchmark cells),
`E5` (`1472`), `E9` Part 2 (`1605`, `1690`, `1621`, `736`), `E11` (`1490`,
`847`, `1097` and Format 6 timing gates) and `E12` (X15 query screens) remain
tracked in `docs/ROADMAP-DETAILS.md`.

- **X15 join estimation, characteristic pairs, bounded key-probing, degree caps
  and factorized join costing (E12: items 454, 697–699, 875–878).** Landed in
  `be36876ba` (`02672f1cc`, `4814aa94b`, `59b885fa9`). Added version 2 JSON
  correlations with characteristic pairs (`697`) and lazily indexed 32-bit
  mapped node-record offsets over Reader 17 `stats.bin` (at most 128 KiB per
  indexed family), bounded key-probing and sampled large-input/subplan estimates
  with metadata preflight and a deterministic budget of two general reads plus
  eight single-column interior reads per group (`698`), single-pattern degree
  caps (`699`), constant-restriction domain identity (`875`), per-split DP
  planning cost reductions (`876`), constant-subject star estimates (`877`),
  short-query parallel split thresholds (`878`) and factorized join costing
  (`454`). Quiet Intel X15 query screens (including large predicates over 8
  blocks and short WatDiv `F`/`C` queries) remain open.
- **F16 Phases 2–4 separate derived-fact layer, canonical `owl:sameAs`
  representatives and incremental equality (E10: item 9 bounded implementation).**
  Landed in `b540fc7a7` (`a3a2fa6f5`, `3779acd49`, `6340a0490`, `5d80e40ec`).
  Added opt-in `storage=layer` publishing an immutable disposable `derived-<seq>.bin`
  v1 (`SPKDRV1`) cache without writing derived quads into the WAL, delta or
  backups, canonical `owl:sameAs` representatives across materialization and
  demand (eliminating `eq-rep-*` blowups), incremental equality maintenance over
  independent fragments, layer-aware scan/join/cache/statistics handling and
  conservative fallback declining physical vector/spatial/pattern-plan rewrites
  on layered snapshots. Durable block-file derived storage, generation remapping
  and query presentation modes remain open under item 9.
- **Versioned mmap binary planner statistics (Reader 17), small-write feed
  hardening, cache/RSS alignment and bounded `q4` streaming (E1 Part 1: items
  700, 996, 40, 88, 91 cores).** Landed in `4f0f9fa3d` (`07a6c32a4`–`4f0a1ef86`).
  Replaced inline characteristic-set JSON arrays with version 1 memory-mapped
  `stats.bin` protected by dataset reader floor 17 across Format 5 and Format 6
  generations, backups, clones and replicas (`700`), added opt-in ordered
  small-write ingestion via `Sparkles-Write-Source` with `503 write-backpressure`,
  `Retry-After` and reserved initial query-pool reader headroom (`996`), aligned
  result-cache weights, retained leases and RSS probes (`40`, `88`), and bounded
  pending wire decodes and the HTTP streaming prefix for skewed SP²Bench `q4`
  streaming (`91`). Quiet Intel benchmark cells (`1`, `452`, `1246`, `600`,
  `448`, `170`) and corpus cold-open/RSS/10M `q4` profiles remain open in E1
  Part 2.
- **Persisted OWL property and individual entailments, frame justifications,
  `imports=fetch`, narrower head fallbacks, cold OWL mapping and Individuals
  paging (E9 Part 1: items 1380, 1381, 559, 736 implementation, 749, 1297).**
  Landed in `22a89b66d` (`746328c75`, `9f310ce9a`, `8aa2f3672`). Persisted kept
  object/data property hierarchies and direct individual types across restarts
  (`1380`), wired arbitrary-axiom justification links in inferred ontology
  frames (`1381`), extended `imports=fetch` across library, bindings and all
  ontology read routes (`559`), narrowed `GET /$/ontology/{ds}?view=head`
  fallbacks (`1297`), implemented cold OWL mapping optimizations and a 1M-class
  cache (`736` implementation, awaiting release-build confirmation) and
  reduced server scans behind Individuals paging (`749`). Quiet Intel default-route
  confirmations (`1605`, `1690`, `1621`) and release-build cold-mapping
  confirmation (`736`) remain open in E9 Part 2.
- **C31 merge requests, preview verdicts, lint check, managed runs graph and
  configurable gate bounds (E6: items 459 core, 1138, 1139, 1375, 1378, 1455).**
  Landed in `b84dda69b` (`110ca75ae`–`d58dede57`). Delivered general merge
  requests for protected branches with durable completion markers and recovery
  pruning (`1139`), required gate verdicts in merge previews (`1375`), SPARQL
  and SHACL lint checks (`1138`), managed `urn:x-sparkles:checks:runs` graph
  registration and branch/parent indexing (`1378`) and configurable gate
  budgets and timeouts with ShEx stage polling (`1455`). CLI/MCP/binding and UI
  gate controls (`1376`, `1456`) remain in Wave F.
- **C33 shape templates, composite agent tools, memory parity and Demo 2.1
  replay (E4: item 462 core and Demo 2.1).** Landed in `c8e578559` (`d65372010`,
  `8821df5a0`, `39f4aa457`). Delivered budgeted SHACL shape templates, composite
  agent tools, CLI/MCP/Python/TypeScript memory parity and the deterministic
  Demo 2.1 (Agent Memory & Reviewed Ontology Evolution) end-to-end replay suite
  with query-before-pin authorization and partial visit-cap reporting.
- **X16 Format 6 (Reader 15), partial compaction, X17 tiered hot/cold segments
  (Reader 16), lazy open/idle unload and serial WAL/required-index/small-load
  implementations (E11: items 455, 1490, 847, 1097 implementations).** Landed in
  `1f2f6da42` (`75549aed2`–`6f74f000e`). Skipped extra disk preallocation
  reservations for unannotated WAL fences fitting existing padding (`1490`),
  made `Arc<Segments>` and `Sparse` required with empty-index directories and
  validated budgeted offset lookups (`847`), routed small first loads into an
  empty store through delta transactions up to `min(bulk_threshold, 8192)`
  estimated quads (`1097`), delivered opt-in Format 6 generations (Reader 15)
  with partitioned vocabularies, shared mapping leases and partial range reuse
  while keeping Format 5 as the default writer (`455`), added X17 tiered
  hot/cold permutation segments (Reader 16) with physical receipts and a
  verified exclusive segment cache, and added opt-in `--lazy-open` and
  `--idle-unload` dataset and branch lifecycle controls. Quiet Intel timing
  gates for `1490`, `847`, `1097` and Format 6 remain open.
- **Maintained SHACL-AF/SPIN rules, recursive incremental SHACL and F13 demand
  table maintenance (E8: items 958, 78, 19 Phase 3).** Landed in `02b568143`
  (`9ab8c8a95`, `79167436a`). Compiled and maintained SHACL-AF and SPIN rules
  over F23 with graph-aware replay (`958`), extended incremental write-time
  validation to recursive SHACL shapes and non-local SHACL-SPARQL constraints
  (`78`), and maintained F17 query-time reasoning tables and `why` provenance
  through F13's fixed-point operator (`19` Phase 3).
- **C30 resource catalog resumable downloads, persistent manifests (Reader 14),
  discovery licence gates and lock-bump proposals (E5: items 458 core, 1390,
  1391, 1470).** Landed in `8a0bebb36` (`02b9801da`, `5f61d0462`, `aa9fa2bb5`).
  Added resumable authenticated HTTP Range downloads verified by pinned digest
  (`1390`), persistent `source-current.json` source manifests retained past
  commit pruning under dataset reader floor 14 across branches, clones and
  replicas (`1391`), redistribution licence gates on catalog search and OLS4
  discovery (`1470`), and credentialed ingestion with vocabulary lock-bump
  proposals (`458` core). Graph Store licence check Intel timing (`1472`)
  remains open.
- **BM25F multi-field search, CJK/Thai/Fuseki analyzers, vector quantization
  and caching, GeoSPARQL datum grids and partial-grant disclosure (E2: items
  24, 34, 35, 50, 75, 82, 250, 251, 1030, 1031).** Landed in `63ef9d3c9`
  (`492f14719`, `cbe2a6dad`, `7711ddadd`). Excluded the inferred graph before
  memory search top-k limits (`1031`), propagated query deadlines into
  embedding requests (`1030`), exposed `--geo-grids DIR` (`24`) and
  `--quantization`, generation-scoped vector result caching, bounded catch-up
  and f16 recall checks (`34`, `82`), wired multi-field BM25F entity documents
  (`35`), SmartCN/CJK user dictionary CLI and Thai/19-Lucene Fuseki analyzer
  mapping (`250`, `251`), and enforced caller-visible partial-grant text
  scoring and disclosure (`50`, `75`).
- **F13 WebSocket live queries, parallel passes, branch and inferred views and
  provenance (E7: items 423, 223, 427, 221, 429).** Landed in `d583f68b3`
  (`c27ddc0ed`, `20ad452ef`, `90ccb4d0c`). Delivered `view.json` format 3 for
  branch selection, `keepCommits` and provenance, WebSocket live-query
  transport under global caps (`423`), multi-threaded view worker pool (`223`),
  per-branch views and `keepCommits` (`427`), incremental views over inferred
  data (`221`) and `view:witness`/`view:why` provenance (`429`). Asynchronous
  graph views (`420`) remain open alongside MCP, Node, JVM and UI view surfaces
  (`424`–`426`).
- **Ask grounding through redirects and `about` context, prompt-cache billing,
  GraphRAG global routing and MCP admin challenges (E3: items 263, 593, 503,
  717, 718, 262, 270).** Landed in `50215fcd3` (`f46ccbea1`, `5b94b7246`).
  Resolved dataset redirects and aliases during Ask grounding (`593`, `263`),
  grounded directly from structured page `about` context (`717`), pinned stored
  Ask disclosure footprints to resolved commits (`718`), wired provider
  prompt-cache billing defaults and diagnostics (`503`), fixed global-versus-local
  GraphRAG question routing (`262`) and emitted `sparkles:admin` scope
  challenges in MCP tools (`270`).
- **CI green-main maintenance (Rounds 2 and 3).** Landed in `d5750b3c3` and
  `11d470e27`, aligning the API compatibility manifest, DESCRIBE binding tests,
  FFI streaming credit, log targets, binding parity entries, prompt-caching
  preset defaults and restricted source fixtures.

### Wave D

- **D10 query execution and planning (453, 1144, 1192, 854, 1197, 84).**
  Collected and streamed queries share one pull executor. Merge spill writers
  and arithmetic filters charge their working buffers. Conditional merges can
  build an `EXISTS` key set on the first match. Wide joins now balance
  non-star patterns and inputs with many variables. The combined Wave D and E
  quiet Intel sweep will check the remaining timing gates.
- **Reviewed inferences and witness accounting (D11, items 18 and 558).**
  The Rust C25 evidence read contract now checks `reviewedOnly` proofs against
  visible accepted projections in graph and layer storage. Missing or truncated
  proofs fail closed. Witness growth reserves spare slots, vocabulary scratch
  and overlapping table allocations. A refused incremental witness update
  restores the previously published proofs.
- **Adaptive compaction and embedded scheduling (item 14).** The server and
  embedded Rust scheduler lower the relative threshold for deletions and
  sustained writes within the configured limits. A dataset or shared store can
  opt in to automatic compaction. Dropping the guard cancels the worker.
  Quiet-host threshold measurements remain under item 14.
- **Object Lock recovery commands (item 1336).** The CLI and server-admin
  routes export and check external S3 version inventories and recover the
  pinned backup even after an overwrite hides the protected versions.
- **F05 backup hardening, Object Lock recovery library, create-only probe and codec
  harnesses (items 442, 1335, 1737; items 1336, 1755 cores).** Landed in
  `8def2b1d9` (`775ed4ee1`, `6dbaf2d5a`). Preserved failed `view.json` definitions
  byte for byte bound by SHA-256 references so they restore paused without blocking
  backups or clones while refusing symlinked view directories (item 442), captured
  and restored dataset `index-settings.json` with unsupported-version refusal before
  publication (item 1335), added the strict `If-None-Match: *` `probe_create_only`
  and `check_replica_bootstrap` conformance probes, `RepoStore` per-operation metrics
  and a backdating fault-injection store for lease/lock expiry tests (item 1737),
  added `compaction_upload_gate` and `repository_codec_probe` harnesses while keeping
  fixed 32 MiB chunking as the default (FastCDC opt-in) and repository zstd reserved
  (item 1755 remains open for running the F11 §6.4 / A11 10.5M-quad upload-byte gate
  and recording comparative zstd evidence), and delivered `ProtectedVersions`,
  `protected_versions`, `shadowed_objects` and `restore_protected` in `sparkles-backup`.
- **X14 physical kernel sharing, strict vocabulary scratch, balanced pure-star
  planning and MCP/binding query credit (items 1305, 1306; items 453, 84, 293, 855,
  1195, 1754 cores).** Landed in `e1483a3dc` (`9cf3427f9`–`240f105f8`). Rendered
  compact MCP pages directly from retained query ranges (item 1305) and unified
  Python lookahead rows and native serialization frames, Node.js wire/stream buffers,
  FFI graph dictionaries and borrowed Python/Jena graph exports onto their originating
  query credit account (item 1306). Shared whole-input SPARQL kernels through cursor
  demand, moved single-batch answers with cursor credit, added controlled shared-prefix
  vocabulary scratch for strict string floors (`1088`), direct scaled-integer aggregate
  fills (`1099`), anti-join MINUS counting with spill recovery (`1252`), ID-filter
  distinct-pass skipping (`855`), dense-integer BIND direct indexing (`293`), open-offset
  whole-row output boundary movement (`1195`) and balanced pure subject-star join
  planning (`84`).
- **A01 shared entity integration and F22 Phase 1 and core Phase 2 maintained analyses
  over C26 (items 396, 899; item 340 Phase 1 and core Phase 2).** Landed in `ec06c4577`
  (`a2c8d6203`, `cb3660f89`, `95b9e01e6`). Completed A01 managed integration over live
  C25 protected review records, C27 availability and temporal verdicts, C26 publication
  and F22 freshness while validating through shipped SHACL shapes and charging each
  input byte once (item 396). Delivered F22 Phase 1 and the core Phase 2 publication
  and invalidation path as the registered C26 `analysis` job kind (`KIND_ANALYSIS`,
  item 899) gated by dataset reader 13 (`ANALYSIS_READER`), with immutable run
  manifests, conservative read dependencies, invalidation, guarded full-recompute
  publication, a background reconciler and privacy-preserving redacted cancellation
  receipts for administrators lacking inspection rights. Remaining Phase 2 C27 timers
  and CLI/UI/MCP workflows are tracked under items 341 and 901, while item 340 moves
  to Wave G for Phase 3 incremental maintenance over F13, configurable auto-refresh
  debounce/backoff/quotas and redacted list entries for orphaned private analysis UUIDs.
- **Compaction delta/vocab extension, `vocab.idx` v2 digest, live `sparkles check`
  retry, branch transaction ownership and C29 snapshot-ID join (items 754, 849, 1178;
  items 14, 848, 409 cores).** Landed in `bc2f6e0a9` (`2dc0277a1`–`a31c1117c`).
  Enforced logical transaction caller ownership across Rust, Python, Node.js and raw
  FFI branch administration including inherited fork ancestors and cycle rejection
  (item 754), added forward and backward segmented base-lookup allocation admission
  tests on compacted format 5 with block cache off (item 849), made `sparkles check`
  retry configuration-history and link inspection up to three times across generation
  switches and history retirement without downgrading persistent damage (item 1178),
  added per-block rank delta planning, ordered IRI tail vocabulary extension and
  Node.js publication progress callbacks (item 14), added sparse index v2 (`SPKVIDX2`, `vocab-idx-digest`)
  SHA-256 digest and group boundary checks at open (item 848; 10.5M and billion-scale
  cold-open measurements remain open), and joined covered C29 disclosure rows by
  snapshot ID under the preparation budget (item 409; quiet Intel confirmation remains
  open).
- **F21/F24 OWL read and classification budgets, durable jobs, soundness and
  fail-closed validation (items 1164, 1207, 1264, 1299, 1309, 1476, 1496, 1498,
  1598, 1746; items 539, 1497 cores).** Landed in `ffc36d281` (`ae022f2db`,
  `9bf121efe`, `f39eb7155`). Added `--max-ontology-triples` (`507 ontology-size`) and
  composed cancellation/deadline polling (item 539; LUBM-1000 and large OBO A7 scale
  measurements remain open), fixed pre-allocation admission across kept/full contexts,
  Horn automaton ε-closures and large enumerated data ranges (items 1264, 1299, 1598),
  fixed Tier D universal-restriction union realization soundness on named successors
  (item 1746), enforced unmapped-triples hygiene across classification, constructors,
  ROBOT chains and retention estimates (item 1309), added `--classify-memory-mb`
  (`classifyMemoryBytes`, item 1496), submitter grant rechecks at classification
  publication (item 1498) and off-writer snapshot taxonomy encoding and digest
  preparation (item 1497; SNOMED CT writer hold-time measurement remains open), enabled
  `chk:UnsatisfiableClassesCheck` over the fail-closed OWL terminology reader
  (item 1207), normalized repeated operands across functional, OWL/XML and RDF readers
  (item 1476), and made SPARQL decoders, SHACL, ShEx and OWL RL diagnostics fail closed
  on damaged undecodable IDs (item 1164).
- **F18 Phase 3 supported derivations in part, demand `DESCRIBE` and OWL 2 QL
  follow-ups (items 193, 1740; items 18, 558, 190 cores).** Landed in `0f2fe4f86`
  (`68ad4ef74`, `0232f2193`, `eb3e95c3d`, `31d318910`). Wired `inferences = "supported"`
  triple protections and Ask `reviewedOnly` over derived facts through compact
  derivation records and F13 witnesses with writer-ordered proof publication,
  rematerialization invalidation and conservative fail-closed SWRL hiding when any SWRL
  rule triple is hidden (item 18), enabled
  `DESCRIBE` under `reasoning=demand` and OWL 2 QL (item 193), completed OWL 2 QL
  individual enumeration, charged fallback schema closure, terminology commit checks
  and factored rewriting tests (item 1740), charged rule-plan construction and
  deletion-search sets and queues (item 558), and added `OnceLock` built-in demand program caching,
  half-cache overlay guarding and direct `AutoReasoner` profile/extras checks (item 190;
  quiet Intel LUBM 10u and `auto` dispatch confirmations remain open alongside item 1244).
- **CI integration fixes and binding parity registration.** Landed in `1394137d8`
  (`2e6c98e6a`). Fixed Clippy warnings, history/spill/audit regressions and registered
  `selectTemporal` (`evidence.project_validity`) as planned binding parity in
  `bindings.toml` (tracked under item 341).
- **C25 evidence closure and C27 valid-time HTTP projection (items 81, 781, 809,
  1315, 1316; item 341 Phase 2 backend).** Landed in `881685dfe` (`a903c4ac7`,
  `f4182960e`, `a44cdf370`–`201feb352`). Qualified C17 handover adoption queries
  (item 81), added claims-ingestion commit-guard refusal, reopen and `candidates`
  regressions (item 781), marked budget-deferred GraphRAG reports `stale` when
  cited evidence ended (item 809), recorded completed dataset deletions by UUID to
  release foreign holds safely (item 1315), added scheduled background foreign-hold
  reconciliation with indexed receipt scans (item 1316), and delivered the
  `temporal` C19 settings kind and `POST /{ds}/temporal/select` NDJSON streaming
  validity projection helper (item 341 Phase 2 backend; event-time UI and C26
  expiry / F22 invalidation remain open).
- **C26 jobs scale, grant intersection, 30-day retention and Git lease fencing
  (items 902, 903, 934, 1600).** Landed in `2da17d795` (`2f53c723f`, `07b2e5b6d`).
  Added the rebuildable ready-time dispatch index, cursor-paged listing,
  per-principal bounds, shutdown fencing and authority publish fence (item 902),
  recorded and intersected submitter effective graph grants with worker grants at
  claim and publication (item 903), added bounded 30-day terminal run-family
  retention protecting recovery and unresolved deliveries (item 934), and fenced
  Git sync commits, merges and prefix updates under the run's live lease
  (item 1600). Item 935 remains open for the quiet Intel idle-overhead check.
- **Glibc floor, Intel timing kit, Namespace retirement and test determinism
  (items 800, 1159; items 527, 762, 1134, 1240 cores).** Landed in `45bef3bf1`
  (`277fbba15`, `1784adaa2`). Enforced the `manylinux_2_28` glibc floor and static
  musl server builds with ELF symbol-version checks in CI (item 800), unified
  `scripts/timing-kit.py` with execution-window instruction counters and
  core-pinned short-query reasoning latency (item 1240 core; optional active early
  stopping qualification remains open in `D9`), bumped the flake `mise`
  version and verified Playwright Chromium in `scripts/check-chromium.sh`
  (item 1159), retired all `nsc-*` scripts and `SPARKLES_NSC_*` settings in favor
  of `scripts/bench-remote.sh`, `scripts/writes-remote.sh`, `scripts/build-host.sh`
  and `scripts/screen-*.sh` with safe variadic `mise.toml` argument quoting
  (item 1134; live Boat/local A/A noise record remains open), hardened Boat disk
  watches and stable build paths (item 762 v1 core complete; Wave G tail remains),
  and removed flaky retries from `.config/nextest.toml` with deterministic waits
  across workspace tests (item 527; both quiet-host F05 A5 p99 < 5 ms backup
  lock-hold checks in `crates/sparkles-backup/src/restore/tests.rs` and
  `crates/sparkles-core/src/store/backup.rs` remain open).
- **Incremental view caps, lazy `ViewRows` streaming and snapshot containment
  (items 224, 430, 507, 545, 1346–1348; item 226 regression).** Landed in
  `b38dc82ea` (`329b2b1e3`, `ad519cf43`). Enforced server-wide `--max-live-queries`
  and per-principal caps across open datasets (item 224), streamed Rust library
  `ViewRows` in bounded chunks via `ViewChunks` (item 430), included
  `union_default_graph` in view checkpoint fingerprints (item 507), propagated
  hidden named-graph existence changes to zero-length `*` paths (item 545), added
  bounded glob-automaton IRI-pattern containment (item 1346), build-time mask
  snapshot containment (item 1347), policy-resolved detached view containment with
  redacted errors (item 1348), and verified change-ring attach/detach behavior
  (item 226; quiet Intel write-screen verification remains open).
- **F23 stratified maintenance core, columnar derivation records and reasoner
  fixes (items 974, 922, 815, 816, 1756; items 836, 837 cores).** Landed in
  `db0bc06db` (`15e56811a`–`5ed7a1486`). Implemented compact columnar derivation
  records (6 bytes per allocated row plus 8 bytes per live binding) with intact-proof
  skip, stale-record repair, witness seeding and budget-exhaustion fallback
  (item 836 core), stratified `noValue` maintenance across negative dependencies
  and visit-estimate deletion dispatch (item 837 core), bounded `all-disjoint-classes`
  joins (item 974), isolated `makeSkolem` equality stage tables (item 922),
  deletion-bounded witness preparation (item 815), preserved abandoned fallback
  `peakBytes` (item 816), and pinned `prp-rng` datatype-range literal typing
  (item 1756). External quiet Intel and Nemo gates remain open under items 836
  and 837.
- **X19 charged buffers, strict decode Wave 3 and cursor correctness (items 441,
  1051, 1104, 1124, 1137, 1173, 1175, 1196, 1211, 1308, 1320; items 1144, 1185,
  1187, 1192 cores; item 1103 earlier in `1c0c1e065`).** Landed in `ccf486be6`
  (`9fd93a818`–`47003aca5`). Moved grouping, sort/filter key decoding, spill
  reading, BIND miss admission and the audited cursor operators onto pre-allocation
  `Charged` buffers so every cursor heap-parity fixture in `cursor_memory_audit.rs` passes
  `Allowance::EXACT` (item 1320), completed
  strict decoding Wave 3 with scoped `FILTER` description credit and retired the
  unused FFI decode bypass (item 1308), bounded shared root-scan headroom by
  `Vocab::max_key_bound` and reconstruction scratch (item 1051), closed
  eager/cursor history admission, deleted-segment conflicts and read-only
  newest-first walks (items 1124, 1173, 1175), closed remote `SERVICE`/`LATERAL`
  admission parity (item 1104), fixed whole-piece ordered top-k ties (item 441),
  post-`EXISTS` variable-map sizing (item 1137), sealed-header merge frame bounds
  (item 1144 core), live timezone cache exclusion (item 1196), and RDFS
  initial-binding scoping (item 1211). Item 1103 (`CountJoin` and eager
  `max_rows_produced` alignment) had already landed earlier in `1c0c1e065`.
- **Rust store API.** Set `StoreOptions::replay_progress` to `None` in existing
  struct literals or use `..Default::default()`. To track replay, pass the handle
  in these options to `Store::open_with_index_settings` or `Store::open_existing`.
  `DegradedIndex::index` and `Snapshot::check_index_config` now use
  `sparkles::store::AuxiliaryIndex`. Its `Text`, `Geo` and `Vector` variants
  return the existing HTTP and JSON names through `as_str()`.
- **Bounded read-view preparation (C29 Phase 3, item 395).** Landed in `fc6b2030c`
  (`eb334ba9b`, `15481639f`, `f67c5f1d6`, `c4ce361fd`, `960f04524`). Bounded
  protection-pattern parsing, planning and execution, retained nested-provider
  accounting (including embedded disclosure-guard policies and deduplicated shared
  owners), dictionary-key graph/predicate decoding and keyed mask-cache probing now
  share one request allowance across restricted eager, prepared and cursor `Dataset`
  queries, local `SERVICE` cursors and SHACL form readers (with per-field value
  admission, release and charged conflict-copy handoffs), while unrestricted reads and
  timeout- or cancellation-only requests retain the ordinary query path.
- **Whole-server and multi-dataset backup completion (F05, item 61).** Landed in
  `4966529a1` (`3a86e00a5`, `fea5b3bce`, `4b7cbe728`, `ac36330d8`, `fea43c5a1`,
  `f2d4e3b09`, `be9642618`, `79be301ee`). Added atomic format 3 `sparkles-backup-run`
  manifests for `POST /$/repositories/{repo}/backups` and `POST /$/server/backups`,
  offline catalog restore (`sparkles backup restore-server` / `restore-run`) with
  `restore-paused/` quarantine for backup policies, repository registrations and their
  storage sidecars, notifications, watches, connections, `models.json` and dataset
  `vector.json` embedding settings, remote `--server URL` CLI wiring across backup and
  repository subcommands, `POST /$/repositories/{repo}/copy` and `sparkles repo copy`,
  immutable format 1 `backup-storage` sidecars pinning FastCDC and S3 storage/Object
  Lock requirements on fresh and cached opens, deferred Object Lock expiry reporting,
  and optional `includeHistory` (`retained-history/1`) capture and restore of F06
  retained generations, pins and `history.json`. Remaining FastCDC default-on and
  reserved repository-zstd decisions are tracked under item 1755.

### Pre-Wave D delivery checks

#### Complete the workflows

Step 3 covers the museum workflows for
curating an identity change, tracking query results, replaying a corrected
claim and restoring a collection. Item 971 completed the reasoning checks
in `16f7dee53` through `55cfccef0`. OWL RL materialization and query sessions
run the same DL-safe SWRL rules. A late equality can connect a property
chain through an inverse role and expose a positive-length cycle. The tests
also cover named aliases of blank nodes, literal value equality, exact result
terms and work limits.

#### Test the limits

Step 4 engineering batches, CI fixes, quiet Intel baselines, the matched
two-revision four-arm query gate and position-corrected sub-0.3 ms latency gate
on `forge`, and the three-pair isolating bisect plus isolated elapsed-time A/B
on `atlas` landed across `55cfccef0..25ab01a58`, closing Pre-Wave D
`Test the limits` and item 1193 (X19 criterion 4 for the external sort). The
narrowed Batch 20B (`Vocab::decode_block_with` in `d9aa59fdc` as leading
candidate) `atlas` small costs and the `forge` `subquery-agg` small cost remain
tracked separately by host in item 1754.

- Storage and write paths bound small edits and vocabulary merges (`b802e9941`),
  complete the external sort memory audit (`3d6b3da29`), share sealed compaction
  vocabularies, prepare spatial updates off the writer lock and emit vectored
  grouped WAL writes (`3921b5fec`).
- Search paths bound spatial joins, nearest-neighbor scans, overlap refinement
  and ranked text scoring with BM25F (`0118a6a2f`), and add graph-scoped vector
  and hybrid ranking with bounded vector memory and publication (`3e6648331`).
- SPARQL execution and planning add resumable seeded path walks, correlated
  `LATERAL` templates, test-gated physical join costing, filter exception masks
  and a bounded ordered exchange (`f70bd78fe`).
- Inference and operations budgets share OWL classification evidence, bound
  tableau and cardinality work, handle Horn saturation under skew and share
  taxonomy lookups (`e42bd50ca`), add incremental SWRL rounds, shared rule
  admission, chase scheduling and shared OWL QL rewrites (`f8e31264d`), and
  bound schema sampling, graph work, retention and freshness, GraphRAG spending
  and catalog staging (`0048fc62e`).
- Batch 24A (`32235a6c1` through `b6365e2e8`) intercepts Linux `writev` and
  `pwritev` grouped WAL writes in power-loss tests (`32235a6c1`) and replays
  short WAL writes (`fc11363bb`), covers live spatial memo limits and mixed
  native graph results (`16e74cc6d`), routes `knows-reach` constant transitive
  cursor counts to the charged sorted-frontier walk (`9c91fb7e3`, `fc11363bb`,
  `b6365e2e8`), preserves spill writer headroom on tight single-column
  `DISTINCT` pulls (`7b34ab745`) and shares adjacent `Arc`-backed text keys and
  stepped decode credit within external sort merge frames (`856f7c008`,
  `fc11363bb`).
- Batch 24B (`162474d56` through `388e7f22f`) keeps GraphRAG cache trim
  coverage under pooled transactional loads (`162474d56`), checks temporary
  disk admission for bulk `POST` into a memory store (`68e0e5f56`), restores
  the request span on streamed response completion so OpenTelemetry records
  streamed query phase and operator spans (`d4708d1a5`) and reports redacted
  settings file errors at the top level during joint `SIGHUP` settings and
  model reload (`ebebef33d`, `66869a3a1`, merged in `388e7f22f`).
- GitHub Actions CI fixes update binding source tracking, stub server connection
  IDs and the streamed bulk-load test (`bebf1f3f2`) and destroy unfinished Node
  `Readable` streams directly without racing async iterator return
  (`31865a232`).
- Quiet Intel Pre-Wave D baseline screens are archived separately by host under
  [step4-baseline-b6365e2e8](docs/benchmarks/synthetic/RESULTS.md#pre-wave-d-quiet-intel-baseline).
  - On quiet `forge`, single-binary commit `b6365e2e8` (ahead of Batch 24B's
    3-line streamed-response span change `d4708d1a5` and GHA CI fixes
    `bebf1f3f2` and `31865a232`) ran the 31-query eager-against-streaming
    matrix at 1.05M and 10.5M triples on 1 and 12 threads across two A,B,B,A
    rounds. All 248 eager and streaming answer checks agree, with
    streaming/eager wall-time geometric means of `1.042` at 1.05M/1t, `1.049`
    at 1.05M/12t, `1.027` at 10.5M/1t and `1.033` at 10.5M/12t.
  - On quiet `forge`, a matched two-revision four-arm query gate compared
    `55cfccef0` (`base-eager` and `base-streaming`) against `b6365e2e8`
    (`tip-default` and `tip-streaming`) across all 31 synthetic queries at
    1.05M triples on 12 and 1 threads in two rounds. All 124 answer checks
    passed with 0 failed checks, 0 missing checks and 0 changed fingerprints.
    Matched `base-streaming` vs `tip-streaming` had zero `>= 0.3 ms` execution
    regressions (execution geometric means `0.974` at 1 thread and `0.993` at
    12 threads; wall geometric means `1.006` and `0.999`), with 18 flags across
    124 metrics: 13 sub-0.3 ms execution flags (3 at 1 thread and 10 at 12
    threads) and 5 wall-time flags (2 at 1 thread on `exists-join` and
    `expr-agg-arg` with flat execution times, plus 3 at 12 threads on sub-0.3
    ms queries `count-all`, `subquery-agg` and `class-predicates`). Two paired
    position-corrected `scripts/x08-gates/latency.sh` (`RAYON_THREADS=1`) runs
    on quiet `forge` (`55cfccef0` vs `b6365e2e8`, streaming shared store, 20
    rounds × 300 timed requests, opposite-order A/B plus same-build control)
    then passed all ten sub-0.3 ms queries at 1 thread with matching answers
    (`the latency gate passes` in both logs, including `not-exists` at
    `0.2549 ms`, `0.9976`, 95% CI `0.9965–0.9986`, `-0.61 µs`): nine queries
    were faster or within the 0.5 µs Intel noise floor, and `subquery-agg`
    passed the 2% gate at `0.1606 ms` (`1.0072`, 95% CI `1.0025–1.0139`,
    `+1.16 µs`). Both the 1-thread `subquery-agg` cost and the 10 pending
    12-thread sub-0.3 ms cells are recorded on `forge` lines in item 1754.
  - On quiet `atlas`, two A,B,B,A rounds (4 runs per revision, 8 runs total) of
    500 single-triple churn commits compared `55cfccef0` against `0048fc62e`
    with zero errors across all eight runs, one cold reopen check per revision
    after runs 1 and 2 of the first A,B,B,A round returning exactly
    `1,053,001` quads, and overlapping throughput and p50 latency ranges
    (`1,421.9` to `1,480.7` vs `1,382.5` to `1,478.4` commits/s, median
    `1,460.5` vs `1,443.1`; p50 `0.644` to `0.652` vs `0.645` to `0.653` ms,
    median `0.648` vs `0.651` ms).
  - On quiet `atlas`, six A,B,B,A rounds on one pinned thread compared the full
    range `55cfccef0..b6365e2e8`. Under a 2 MiB spill cap, `order-by-few-keys`
    drops 9.5% in instructions (`0.9054`) and 12.4% in CPU time (`0.876`),
    `order-by-many-keys` drops 26.3% in instructions (`0.7372`) and 28.5% in
    CPU time (`0.715`), and `order-by-expr-spill` stays within noise (`0.9982`
    instructions, `1.016` CPU time), qualifying the spilled `ORDER BY` workload
    including few distinct dictionary keys. On the paired unbounded screen over
    the same full range, `knows-reach` drops 30.1% in instructions and 21.8%
    auto or 21.4% streaming in CPU time (`0.782` and `0.786`), seven query-mode
    pairs across four queries flag higher (`order-by-full` `1.0222` and
    `1.0221`, `optional-chain` `1.0095` and `1.0094`, `star-join` `1.0127` and
    `1.0133`, streaming `distinct-join` `1.0023`), and streaming `distinct-obj`
    (`0.9934`, 95% interval `0.9801–1.0028` spanning `1.0`) flags for its wide
    interval. A subsequent three-pair quiet `atlas` bisect (four A,B,B,A
    rounds, 20 counted requests) flagged 7 of 8 pairs on `55cfccef0` vs
    `b802e9941` (Batch 20B, with `Vocab::decode_block_with` in `d9aa59fdc` as
    the leading candidate for item 1754), and measured zero flags within the
    instruction noise floor (`0 of 8 flagged`, `verdict: clean`) on both
    `b802e9941` vs `3d6b3da29` (Batch 20A / item 1193, `order-by-full`
    `0.9997` / `0.9996`, `distinct-join` `1.0000` / `0.9991`) and `3d6b3da29`
    vs `b6365e2e8` (`order-by-full` `1.0000` / `1.0000`, `distinct-join`
    `1.0000` / `1.0001`). An isolated interleaved elapsed-time A/B on quiet
    `atlas` (`b802e9941` vs `3d6b3da29`, four A,B,B,A rounds, 20 timed
    requests, user busy loops, valid with 2.8% spread and 0.00% steal,
    identical sorted TSV answers) confirmed `distinct-join` (`1.279` to
    `1.276 ms` `execMs`, `0.998`, per-round B/A `1.000`, `0.998`, `0.995`,
    `0.998`; `2.904` to `2.901 ms` wall, `0.999`) and `order-by-full`
    (`15.928` to `15.710 ms` `execMs`, `0.986`, per-round B/A `0.954`,
    `1.012`, `0.983`, `0.996`; `49.240` to `49.225 ms` wall, `1.000`), with
    `0.992` `execMs` and `0.999` wall geometric means, closing item 1193 and
    X19 criterion 4. The first item 1754 recovery experiment (`a7de39ac7`,
    reverted in `25ab01a58`) is archived alongside the bisect records and
    recorded in
    [Performance experiments not adopted](docs/PERFORMANCE-EXPERIMENTS.md#storage-and-indexes).

#### Shared resource admission, storage and compaction

- Point reads remain sparse across scans and repeated cache evictions with checked
  block-key boundaries (`173634c9b`). Sparse vocabulary writers check key widths and
  cumulative offsets while numeric column writers fall back to lexical vocabulary
  keys on `u32` rank overflow (`82464e1c8`, `5b9289679`). On the reader side,
  vocabulary openers validate boundary offsets and block counts consistently while
  normal opens defer interior offset checks until lookup (`250ed42d1`), poll sparse
  key comparisons (`6585e6eae`) and refuse corrupt base probes before allocating
  delta IDs (`b81344c14`).
- Bulk loading latches final-write failures and validates source history before
  publication (`0c90c1aab`), routes parsing, vocabulary, sorting and statistics
  through shared bulk-load grants (`270fc1bab`), schedules concurrent independent
  documents under one byte grant (`e7f3a7f8d`, `db2a869e7`), and shares exact
  per-graph replacement staging and charged statistics collection across builds and
  compaction (`f53caa11c`, `250ed42d1`, `335cdef9b`).
- Online compaction meters output and drains oversized publication tails outside the
  writer lock (`06c673250`, `250ed42d1`). Startup WAL recovery and reverse history
  replay stream validated records under bounded scratch (`6da4536a6`), and store
  change capture applies the same limits to cached and replayed deltas (`192707058`).
- Shared memory and per-volume disk admission now cover retained caches, inference
  and index owners, timeline metadata, spatial columns, vector and `SERVICE`
  payloads, backup reservations, and unwritten bytes across spill and storage
  writers (`86f59057e`, `22f59bd99`, `5554363a7`, `29c2fedbc`, `84538d7c9`,
  `0bc0beaac`, `c2fdd8059`, `8971be02d`, `959a1a4f2`).

#### Query execution, spill, federation and live queries

- Query planning and execution admit checked BGP variables, graph groups, root
  plans, closure paths, `OPTIONAL` join storage and spilled join chunk addresses
  before construction (`966ce01dd`, `470c2ca55`, `8c8b2e41c`, `90cd85e2e`).
- Composite probe keys are computed on demand for eager joins and bounded counts
  (`2d6c40e10`), and vector rejoins admit cumulative matching rows before growing
  cursor batches (`bc599554f`).
- Grouping spill carries `COUNT` multiplicities and admits `DISTINCT` frames
  (`2ee5d1325`, `38572b579`), while oversized ordered prefixes and expression, band
  and keyless joins spill under bounded memory (`53a0fb36e`). First-row hash join
  planning and cache-provenance reporting are shared across eager and cursor
  execution (`ff9d9b686`).
- Federated `SERVICE` execution reserves transfer bytes, interrupts stalled remote
  requests on cancellation and propagates outbound admission timeouts through eager
  `SERVICE SILENT` bound joins (`732001436`, `38572b579`, `ef67baaf0`, `959a1a4f2`).
- Live queries advance resume checkpoints only after a complete snapshot or reset
  page (`e17be33b9`), enforce active named-view and live-query limits at rebuild and
  read time (`c3a4ea8ff`, `534f46bd4`), and generate SSE pages on demand under
  shared byte and per-principal admission (`5a5332ed4`).

#### Reasoning, classification and validation

- Lenient OWL property mapping resolves property kinds in deterministic waves and
  samples warnings once (`df6bd74c4`), infers disjoint class members while warning
  on unmapped n-ary axioms (`73fb21b34`), and preserves reserved vocabulary while
  charging each unmapped list once (`621cb5d02`).
- Deletion dispatch and proof search poll work and admit wide bindings before growth
  (`b94f79d84`, `85b2cc44c`), while selective property-value postings prune
  multivalued OWL 2 RL key candidates (`3fb65ca3c`, `d06c75658`). Graph-scoped
  reasoning changes probe explicit deletion paths on demand (`0e6b722cd`), and
  reasoning diagnostics reuse authorized hypothesis overlays with batched probes
  (`80ff2302b`, `8806f64f4`).
- DL settlement meters pending obligations and releases scratch on every exit
  (`eed3a4d76`, `d96d56d35`), OWL profile checking bounds expression walks and
  defers unused reader and range indexes (`5e252d7c4`, `d06c75658`), and retained
  classification paths share coverage transitions and release optional state on
  refusal (`c236acc6f`). The forge OWL 2 DL benchmark record was refreshed for
  `daed58f82` (`adcc0d425`, `236fbb98a`).
- Explicit inference overrides suppress materialized and on-read inference across
  HTTP, Node and CLI clients (`1525e197f`, `10661f06f`, `ed360bc99`), declared
  `queryReasoning` locks apply across HTTP and startup writes (`9e7176c1f`),
  named-graph inference freshness checks reversed histories and copied stores
  (`4b0612d26`), and background reasoning refresh isolates admission and publication
  rechecks (`c9bbbb327`, `ddd1ec599`).
- ShEx guards check reverse dependency offsets and two-state reader limits
  (`9483d06bd`), and incremental validation checks simultaneous selector and inverse
  path edits against full validation (`56682ff10`).
- Item 1753 reverted the single-cycle shortcut from `019b66b63` in `200107e5d`
  after a [quiet-forge comparison](docs/benchmarks/reasoning/RESULTS.md#directed-closure)
  found matching answers and a 2.6% slowdown on the 1,024-vertex cycle. A second
  quiet-`forge` comparison of `0a5ce3938` against `d359588bd` ran 30 AB/BA pairs
  with 10,000 bootstrap resamples and zero answer mismatches. At 128 vertices,
  medians were 3.755 vs 3.708 ms on `cycle` (B/A 0.9939, 95% CI 0.9167–1.0310),
  3.768 vs 3.792 ms on `chord` (0.9887, 0.9464–1.0552), 2.388 vs 2.220 ms on
  `chain` (0.9319, 0.9121–0.9460) and 2.508 vs 2.445 ms on `mixed` (0.9729,
  0.9613–0.9990). At 1,024 vertices, medians were 95.429 vs 96.637 ms on `cycle`
  (1.0209, 0.9988–1.0380), 95.309 vs 97.004 ms on `chord` (1.0143,
  0.9954–1.0317), 49.809 vs 45.449 ms on `chain` (0.9188, 0.9001–0.9336) and
  52.431 vs 51.231 ms on `mixed` (0.9816, 0.9587–1.0098). Every `cycle` and
  `chord` 95% interval spans `1.0`, while `d359588bd` is 6.8% to 8.1% faster on
  `chain` and 2.7% faster on `mixed` at 128 vertices. The unverified 9.3%
  slowdown did not reproduce on quiet `forge`, closing item 1753.

#### Server runtime, CLI, MCP and deployment

- HTTP endpoints enforce ingress and response backpressure under shared transfer
  credit (`54577f3a0`, `55fffc326`), GraphQL serializes wire output once within a
  byte grant, and formatter and linter workspaces keep separate budgets (`dc9c49cda`).
- CLI and SDK commands reject conflicting targets and inputs, require explicit local
  creation, preflight multi-file loads, publish staged exports after codec close,
  version machine-readable reports, discover installed capabilities and stream typed
  loads and patches with checked receipts (`1e9fab752`, `a7d3bf471`, `b788d5b1e`,
  `73cc335e4`, `958209f52`, `778d7950b`, `ec7b69b51`, `b1180bebd`, `3408e841d`,
  `2019e9205`, `5161d9280`). Remote update previews require advertised support and
  explicit batch boundaries (`50545d1ec`).
- Checked resource units, unified operation deadlines and typed client diagnostics
  preserve failure causes and verifiable write refusals across clients (`5d201f002`,
  `1aac1ebae`, `6b4eb8b2c`, `7267ffbf9`).
- Server startup, supervisor shutdown, compiled deployment and Fuseki plans, and
  atomic policy and model reloads publish one validated generation while keeping
  probes available and draining replication workers (`a6de296b7`, `e33837fef`,
  `00997597b`, `b593003dc`, `06598359b`, `41bb4eac2`, `438d11ffa`, `ca5344435`).
- MCP transports bound stdio and HTTP intake, drain pending replies on EOF, report
  unknown outcomes by request ID, isolate memory sync state by branch while refusing
  off-main server extraction before import (`2dea9a4cc`), diagnose local memory
  settings and database owners, and pin SELECT previews and cursors to ordered
  snapshots (`49661ce53`, `e5476ac79`, `6c93172da`, `0d1d9a0bd`, `29b1875fc`,
  `8fe5629ea`, `e21e1ffb8`, `7dbc9a7f3`).

#### Language bindings and clients

- The Rust API exposes pinned snapshot reads, reusable parsed queries with typed
  parameters, byte-bounded embedded and HTTP cursor ownership, and independent index
  and compaction observers (`aabeb27cc`, `4b27fc19d`, `0545892c4`, `d2293f8eb`,
  `9e4ff1427`, `72abb475f`).
- Python adds snapshot-pinned streaming quad scans, typed native administration, and
  generated sync and async HTTP dataset adapters with verified write outcomes
  (`f3f1ded8c`, `2e5993448`, `12113680c`).
- JavaScript and Node align local and remote query settings, publish declared SELECT
  projections before yielding rows, select result writers by query form and bound
  streaming transfers and manual bulk writers (`35bd43954`, `ad16682f9`, `059666431`,
  `22246c80d`, `03308ff73`, `b2b078906`).
- JVM adds a typed Java HTTP client (`fab11f91c`) and pins Jena loads, prepared
  results, probes and cursor budgets to transaction boundaries (`a24a0f97f`,
  `03164ceb2`, `6b11f5fb5`).

#### Workbench, museum guides and extension decisions

- The Workbench unifies accessible theme tokens, keyboard and touch controls
  (`663bb5903`, `aa97ee141`), guards saved reads and branch-bound forms and fix
  previews (`412dbaddc`, `371cddf29`), pins query runs, comparisons, uploads,
  downloads, table sorting with transitive collation ties (`f211c59af`) and
  historical navigation to their original scope (`7ce9d18f1`, `8ef4fc63b`,
  `bc6131c1a`, `cdeb63151`, `015e3eb63`, `8900683ab`, `75c56c9dc`, `d2de13235`,
  `9575ad652`, `e079a49a2`), and adds scoped ontology comparisons,
  paged unsatisfiable classes, validation queues, graph/text/map exploration, pinned
  change review, accessible renderer fallbacks, dataset import onboarding, scoped
  health/task history, retrieval comparisons, citation-filtered memory review and
  Ask turn recovery (`0926ce06c`, `82ddbe0c3`, `af0b2f4e3`, `70a657b14`, `84634d290`,
  `91b8eba37`, `86b172a51`, `37be25ce3`, `46e149036`, `9a5ebf2ca`, `c7589c1d1`,
  `6768a09e6`, `b59479a18`, `470cfda2c`, `9e39a8f51`).
- Public documentation aligns the README, overview, capability matrix, comparison,
  reference chapters, benchmark charts and museum tutorials across querying,
  ontology/validation and memory/evidence workflows (`4fe3aeeff`, `1c8ddab09`,
  `236fbb98a`, `01d0bce5a`, `489761538`, `5da8bc4d9`, `fd122e030`, `73f1db4e3`,
  `9e70f2668`, `dbf08e7fb`, `a19e42b3c`, `ee74c2202`, `8ec480a0e`, `f5cf7513b`).
- All seven extension proposals now have recorded engineering decisions in
  [docs/specs/EXTENSION-DECISIONS.md](docs/specs/EXTENSION-DECISIONS.md)
  (`85bf05ddb`, `236fbb98a`). Portable read receipts, executable answer contracts
  for merges and lossless Arrow result batches proceed under Wave G, while first
  changed answer across revisions, scoped retrieval explanations, federated read
  consistency records and offline answer reproductions are deferred with explicit
  reopen criteria.

### Graph query responses

- Native JSON now returns all statements of a CONSTRUCT that can name graphs in
  `quads`, including default graph statements with a null graph. Clients that read
  `triples` for those statements must read `quads` instead. Plain CONSTRUCT and
  DESCRIBE still use `triples`. Both executors ignore `send` for RDF graph formats
  and encode default graph statements as triples in RDF Thrift and RDF Protobuf.
  See the [API notes](docs/API.md#applicationx-sparklesjson-ui-result-format).

### Key matching, OPTIONAL probes and remote calibration

- Item 1527 added selective shared-value postings in `84cfd3bed`. The
  [key matcher](crates/sparkles-owl/src/classify/world.rs) checks full keys,
  records dependencies and falls back to dense matching. The spanning forest
  in `8bb5f5e7d` preserves these checks. Memory-test calibration is separate.
- Item 494 added per-batch OPTIONAL probes in `fbbf77ae8` with bounded
  fallback for ineligible inputs. The [cursor cases](crates/sparkles-core/tests/cursor_optional_probe.rs)
  cover the probe. Items 495 and 854 track separate costs.
- Item 1133 compared two remote screens. Boat reported geometric means of
  0.85–0.955 and 0.93 against 1.03–1.05 and 1.03 on Namespace. A Boat run
  comparing identical builds showed 2% bias. The quiet Intel comparison
  remains the [screen of record](docs/BENCHMARKING.md#explicit-remote-executors).

### Replication design, classification and query execution

- Item 280 settled the [replication design](docs/specs/F10-replication.md#13-replication-and-high-availability-design)
  for a single writer, mutual TLS enrollment, family captures and continuous archiving.
  It specifies synchronous quorum, epoch fencing on both sides, read routing,
  auxiliary indexes, encrypted data, paused jobs and Kubernetes deployment.
  Item 66 retains the implementation and seven verification gates.
- Item 793 compared incremental OWL 2 EL classification with ELK 0.6.0 across
  [300 pinned cases](docs/benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk)
  on Atlas. Item 1725 checked the [incremental classifier and same-tier rebuilds](docs/benchmarks/el-classification/RESULTS.md#atlas-confirmation)
  for item 753 on the same host.
- Item 1105 made admission use the [cursor's merge key check](docs/specs/X14-unified-executor/SPEC.md#one-join-kernel-library)
  for OPTIONAL. A concatenated UNION supplies no merge order.
- Item 570 enabled eligible single-key merge OPTIONAL conditions with EXISTS
  in automatic execution. On [Forge](docs/benchmarks/memory/RESULTS.md#automatic-exists),
  the forced streaming to eager time ratio stayed below 1.10 in every round
  for `knows-fail`, `knows-exists` and `knows-mixed`.

### SROIQ(D) tableau and coalesced inverse-aware guarded bounds

The Horn bounds tableau (`classify::bounds::tableau`) now covers SROIQ(D) with nominals
(`ObjectOneOf`, `ObjectHasValue`), positive and negative object and data ABox assertions,
`SameIndividual`, `DifferentIndividuals`, anonymous individuals, nominal-safe pairwise
anywhere blocking, the `o`-rule and `NN`-rule for at-most cardinalities on nominals,
linear wide-disjointness indexing, simple-role universal absorption (`IfAtom` and
`IfSome`), recursive definition unfolding, an O(1) undo trail, model-cache candidate
filtering and a full-ontology realization fallback (`settle_full`). Medium open-class
modules (`32..=2500` axioms, up to 512 open seed classes) route directly to the SROIQ(D)
tableau before Tier D module saturation, speeding up previously settled inputs on `forge`
at four threads (`ore_ont_11554` 2.56 s, `ore_ont_1603` 2.16 s, `ore_ont_7532` 5.31 s,
`ore_ont_5107` 1.22 s).

Guarded bounds now include `ObjectPropertyRange` in global universal refutations and
lemmas, coalesce unconditional complement existentials `⊤ ⊑ … ⊔ ∃p.¬B` per
`(profile, property)` with target-profile refinement, multi-target `∀p.F` exemption union,
functional `ObjectHasValue` witnesses and inverse back-witness skip profiles, guard
non-leaf existential specializations, and keep probes on named `∀p.F` fillers when inverse
or symmetric properties are present.

Eight more ORE 2015 DL inputs now classify completely on `forge` at four threads under
default budgets with byte-identical taxonomies and realizations across one and four
threads under both cautious and eager expansion: `ore_ont_5964` (1.53 s), `ore_ont_10702`
(5.46 s), `ore_ont_3262` (1.69 s), `ore_ont_9899` (3.59 s), `ore_ont_9429` (8.36 s),
`ore_ont_15526` (5.31 s, closing roadmap item 1751), `ore_ont_7499` (5.54 s) and
`ore_ont_5548` (20.20 s). Konclude 0.7.0-1138 on `atlas` matches the first seven strictly
with zero taxonomy or realization differences (and exhausts 12 GiB during precomputation on
`ore_ont_5548`).

### DL-safe SWRL rule parsing and OWL 2 DL classification

`sparkles-ontology` and `sparkles-owl` now parse and round-trip SWRL `DLSafeRule`
axioms across functional-style syntax, RDF/XML, Turtle, OWL/XML and JSON as a typed
`DlSafeRule` (`DLSafeRule`) AST covering `ClassAtom`, `DataRangeAtom`,
`ObjectPropertyAtom`, `DataPropertyAtom`, `SameIndividualAtom`,
`DifferentIndividualsAtom` and `BuiltInAtom` (closing roadmap item 970). SWRL
variables and `swrl:AtomList` nodes remain out of individual assertions and entity
signatures, non-DL-safe rules emit an `unsafe-rule` diagnostic and fail OWL 2 DL
profile checks, and `DLSafeRule` axioms are excluded from the OWL 2 EL, QL and RL
profiles.

`sparkles-owl`'s classifier now evaluates `DLSafeRule` axioms under sound OWL 2 DL-safe
semantics (advancing roadmap item 971), binding individual variables strictly to named
individuals so unnamed existential witnesses never trigger rules. A four-stage metered
evaluator combines an OWL-only lower bound, a rolled-up upper-bound sandwich, a sound
forward-chaining fixpoint with `swrlb` built-ins and `DisjointClasses`-entailed
inequalities, and exact conservative OWL 2 DL grounding via a fresh auxiliary linking
property, declining cleanly on non-DL-safe rules or unsupported built-ins whenever the
lower bound remains consistent. On `forge`, `ore_ont_2526.owl` now classifies
completely and consistently in 1.77 to 1.99 s with strict Konclude 0.7.0-1138 agreement
on `atlas` across taxonomy and realization, `ore_ont_10860.owl` certifies completely
inconsistent in 1.32 to 1.38 s, and `ore_ont_2669.owl` certifies completely
inconsistent in 0.23 to 0.24 s, each byte-identical across one and four threads under
both cautious and eager expansion.

### Horn bounds refinements and synthetic root for individual-free data attempts

The Horn bounds now settle seven more of the held-out and final ORE 2015 DL inputs:
`ore_ont_5107` (closing roadmap item 1752), `ore_ont_2313`, `ore_ont_15682`,
`ore_ont_16666`, `ore_ont_2792`, `ore_ont_3917` and `ore_ont_7729`. Classes with no
individual type and no descendant of a different profile assert their profile directly
without allocating probe classes, keeping large terminologies such as `ore_ont_7729`
(152,127 classes) within the 1 GiB ceiling. Guarded bounds now also split `ObjectOneOf`
enumerations into singleton nominal disjuncts, simplify double negations, derive
universal, local-functional and cardinality refutations and lower-bound lemmas closed
under `SameIndividual`, specialize existential and multi-successor at-least restrictions
against universal restrictions, emit complement site disjointness, enforce singleton
nominal coherence, scope shunning to affected profiles, retry deterministic mixed picks
when initial bounds are inconsistent, and fall back to syntactic `⊤⊥*` star-locality
modules when the terminology-only module of open classes names an individual. An
individual-free ontology with a reflexive object property or self restriction now enters
the rooted data attempt through an anonymous synthetic root individual omitted from
realization output. All seven newly settled answers match across one and four threads
under both cautious and eager expansion, and agree with Konclude 0.7.0-1138 on `atlas`
(with `ore_ont_15682` matching exactly once its 23 `DatatypeDefinition` axioms over
`xsd:double` intervals, which Konclude ignores, are expanded in place).

### Deferred automaton states keep large Horn runs within budget

When a Horn saturation passes its memory budget, the classifier now retries with eligible
unfolded automaton states deferred instead of falling back immediately to the EL rules,
leaving eager Horn and EL saturation unchanged and setting `Stats::horn_deferred` when the
retry finishes within budget. Contexts publish compact sorted profiles separating upward
need tokens, zig-capable return markers, downward need tokens that flow only into
zig-capable successors, and existential-trigger role tokens closed under right-composition.
Small disjointness groups defer both sides without self-wakes via peer tokens and per-link
conflict tags, while conjunction conflicts and larger disjointness sets resolve through a
linear-time hyperedge greedy independent-set pass. Disjunctive worlds wake reachable lazy
global contexts when a context becomes world-real. On `forge` at four threads under default
budgets, `ore_ont_9835` now classifies completely through the bounds in 10.8 s and 17,312
conjunctions (down from 45.1 s and 345,668 unrestricted, verified strictly against Konclude
0.7.0-1138 across one and four threads under both expansion strategies), and `ore_ont_11196`
and `ore_ont_11553` finish their Horn runs inside the default 1 GiB budget in 16.3 s and
15.7 s with byte-identical taxonomies and realizations to unrestricted eager Horn runs.
On `ore_ont_9724` (former roadmap item 1292), eager Horn saturation already fits within
the default memory budget on `main` without invoking deferred retry or falling back to EL.

### Split upper bounds and an SRIQ(D) module tableau settle Tier D module blowups

The Horn bounds path now closes all seven ORE 2015 DL inputs whose open-class modules
previously passed Tier D's conclusion or memory bounds (`ore_ont_11554`, `ore_ont_1603`,
`ore_ont_7532`, `ore_ont_11695`, `ore_ont_13229`, `ore_ont_5162` and `ore_ont_9791`).

Split upper bounds (`classify::bounds::split`) keep classes with at-most restrictions of
two or more satisfiable by splitting each positive restriction `≤n R.F` over a named
filler `F` into `n` pairwise disjoint part classes `W1 … Wn` with `≤1 R.(F ⊓ Wk)`, placing
later witnesses of matching at-least restrictions into `W2 … Wm` and marking all other
elements with `made` (`F ⊓ made ⊑ W1`). Classes above a slot filler or reachable from one
through guarded unions take `made` on probes rather than axioms so later witnesses stay
satisfiable. Split bounds guard counted definitions and unions of named classes, run an
avoiding pass over extra superclasses left by earlier bounds, and shift later picks of
nested unions to break phase alignment. The lower bound adds the Horn axiom
`F ⊓ ∃R⁻.(H1 ⊓ H2) ⊑ A` whenever `H1 ⊑ ≥n R.A`, `H2 ⊑ ≤n R.F` and `A ⊑ F` holds in the
lower bound. Once the lower bound is final, upper bounds fold into a compact streaming
intersection and release their taxonomies and closures immediately, and the discretionary
bounds ceiling adds the 1 GiB Horn floor on top of the live fallback state so one-thread
and four-thread runs share the same headroom.

Modules with reflexive object properties or self restrictions receive one fresh asserted
individual of `owl:Thing` for their Tier D settling run. When Tier D still passes a bound
on the module, a metered SRIQ(D) tableau (`classify::bounds::tableau`) settles open rows
one satisfiability test at a time with pairwise anywhere blocking, dependency-directed
backtracking, ε-eliminated automata for regular object property chains, self-loop tracking
and merging for reflexive properties and `ObjectHasSelf`, irreflexive, asymmetric and
disjoint simple properties, and local datatype satisfiability checks through `dtcheck`.
`Stats::bounds_split` and `Stats::bounds_tableau` report the split bounds kept and
tableau tests run for a certified answer.

On `forge` at four threads, all seven inputs classify completely within default memory
(`ore_ont_1603` in 2.7 s, `ore_ont_11554` in 7.8 s, `ore_ont_7532` in 13.3 s,
`ore_ont_11695` in 13.5 s, and `ore_ont_13229`, `ore_ont_5162` and `ore_ont_9791` in
21.4–22.2 s) with byte-identical taxonomy and realization outputs across one and four
threads under both cautious and eager expansion. Konclude 0.7.0-1138 on `atlas` matches
all seven strictly on consistency, reduced taxonomy (0 unentailed, 0 missing across all
189,316 classes) and realization. Roadmap item 1748 retains the remaining four Horn-rule
memory blowups.

### Automatic execution always streams

`ExecutionMode::Auto` now opens a cursor for every query, as `Streaming` does, and
`ExecutionMode::Eager` collects the whole answer. The HTTP server commits an `auto`
response once its body is known or passes 1 MiB, and a `streaming` response at its first
batch, so the two differ only in the response's commit point. The automatic admission
layer, the eager memory retry with its `eagerMemoryRetry` plan counter, the
`sparkles_spill_eager_retries_total` metric and the eager-against-cursor history of the
in-place quick runner are gone. The quick runner still runs a text that was quick last
time on the worker that received it. A request with initial bindings, such as a stored
query run with parameter values, still runs eagerly under `auto`. A query that automatic
execution used to keep eager for speed now streams, which the forge and atlas matrices of
the executor merge measure.

An `auto` answer whose whole body fits the 1 MiB response buffer is sent with its
`Content-Length`, as an eager answer is, also when it ran on the blocking pool. An answer
written from a cursor, under `auto` or `streaming`, adds the work of its spatial
operators to `sparkles_geo_candidates_total`, `sparkles_geo_refined_total` and
`sparkles_geo_matches_total`, which only eager answers counted. Roadmap items 498, 1087,
1145 and 1221, which concerned the choice between executors or the eager retry, are
closed.

A Node.js result of an `auto` query, which is the default outside a transaction, has no
`size`, as a `streaming` result has none. A caller that needs the count before reading
passes `execution: 'eager'`. The JVM binding's automatic execution streams CONSTRUCT and
DESCRIBE quads from a graph cursor, where it failed with `automatic execution returned a
graph cursor`, and runs a query with initial bindings eagerly, as the server does. A
streamed query's `Execution.timing` carries the cursor's parse, plan and execution times
for the work of its first batch instead of zeros.

### Horn bounds assign their picks and take lemmas into the lower bound

The Horn bounds settle ten more of the 384 held-out and final ORE 2015 DL inputs. A
third round of guarded upper bounds gives each profile picks of its own. The successor
of a restriction takes the exemptions that the restriction's filler and the range of its
property give it, an individual without a name those of the classes it is asserted in,
and a profile leaves out the disjuncts that a told disjointness rules out for its
classes. The picks of a profile follow one another, so a pick that makes a second union
apply takes a disjunct of it that fits, and the bounds of a round take the disjuncts
that are left in turn. Further bounds avoid the classes that the earlier ones still add.
A universal restriction over a restriction that makes an element is read as a clause of
the successor, and a definition with a universal restriction gets a second pick through
a fresh class that stands for a complement.
The lower bound now also takes the Horn clauses that the axioms outside Horn are read
as, and lemmas: when a class is disjoint from some disjuncts of a clause, its elements
are in the least classes above the disjuncts that are left. A fallback that is
inconsistent beside a consistent Horn lower bound is settled by a run of Tier D on the
axioms that the fallback took. The module of the open classes is read beside an axiom
that holds the top object property where a disjoint union keeps it, such as an inclusion
of a property in it or a declaration of it, and beside the bottom object property. When the module does not
settle the open classes, the assigning round runs once and the module of the classes
then left is tried again. The bounds read at most 268,435,456 row entries in one call,
up from 67,108,864.
On `forge` at four threads with a 180-second limit, 345 of the 384 inputs classify
completely against 335 at `18225ae6e`, 38 stay partial and one times out. No complete
input lost its answer, the 335 keep their taxonomy and realization bytes, and the ten
new answers are the same at one and four threads under both expansion strategies.
Konclude 0.7.0-1138 on `atlas` agrees with the ten and with the 13 inputs of the guarded
bounds, on the reduced hierarchy and on the named types of the individuals. The seeded
test compares the bounds with the unbounded run under five settings, two of them over
the shapes that this change reads. The 26 inputs whose bounds still decline take 192 s
in total against 157 s, which roadmap item 1745 carries with the cases that still
decline.

### Guarded Horn bounds settle individuals that split a union

The Horn bounds that settle an ontology after Tier D falls back declined when no pick of
a disjunct was consistent for every element, as with `Person ⊑ Male ⊔ Female` beside one
asserted `Male` and one asserted `Female`, or with an enumeration whose members differ.
The classifier now builds guarded upper bounds for such an ontology. Each axiom that is
not Horn is read as clauses, and a clause is strengthened to one disjunct only for the
elements that are not known to satisfy it already. A named individual or class is exempt
when a run of the lower bound proves a witness of the clause for it. Every restriction
that makes an element gives the element the guards of its class, and a second round
applies an existential restriction only to an individual without a known successor.
`Stats::bounds_guarded` counts the guarded bounds of a certified answer.
An upper bound also picks one value of an enumerated data range and one operand of a
union of data ranges, and an element with a value of such a range takes the pick of
that value. A lower bound replaces an enumeration on the right of an inclusion by the
classes it proved of every member. The module of the classes left open reads an
inclusion of an enumeration in a class with the assertions, so an ontology with such an
enumeration can still settle its open classes on a module without an individual.
On `forge` at four threads with a 180-second limit, 335 of the 384 held-out and final
ORE 2015 DL inputs classify completely against 322 at `464ea5551`, 48 stay partial and
one times out. No complete input lost its answer, the 322 keep their taxonomy and
realization bytes, and the 13 new answers are the same at one and four threads under
both expansion strategies. A seeded test compares the bounds with the unbounded run on
300 generated ALCHOIQ ontologies under three settings, one of which splits a union and
an enumeration across individuals. Konclude 0.7.0-1138 on `atlas` agrees with the 13
inputs, on the reduced hierarchy and on the named types of the individuals, and roadmap
item 1745 tracks the cases that still decline. A fallback whose bounds
decline pays for their Horn runs, which took the 36 such inputs from 159 s to 182 s in
total on that host. Roadmap item 1746 records a type that a run of Tier D without a
bound misses for a named successor under a universal restriction over a union, which
the comparison found.

### Streamed queries answer as eager ones do

Eight differences between a cursor and the eager executor are gone, ahead of automatic
execution streaming every query. An algorithm call that is the whole pattern of an
EXISTS no longer trips a debug check in a streamed query, which answered HTTP 500 under
`execution=streaming`. A DESCRIBE answered whole from a cursor sets
`Sparkles-Describe-Truncated`, and `CursorStats` has the new `describe_truncated`. A
streamed request whose DESCRIBE limits its triples buffers its first bytes, so that a
description that ends within the buffer carries the header too.

A streamed query reads the full-result cache for its whole plan and fills it once it
completes, so a repeated query gets its cache hits back. The copy is cache storage
outside the query's budget, as the eager insertion copy is. It is charged to the
server's memory pool and given up when the pool cannot hold it or once it passes the
cache's largest entry, an eighth of the cache. A cached answer that the query's budget
cannot hold runs the plan, counts as a miss and leaves the entry as it is. A projection
or a slice of one scan, which a SELECT cursor reads in place from the index, skips the
cache.

An answer that a cursor writes has operator spans under `sparql.execute` with
`--otel-plan-spans`, from its plan when the answer ended. RDF Thrift, RDF Protobuf and
the native document write a cursor's default-graph statements as triples, as the eager
writers do, and the native document starts `quads` at the first named-graph statement.
A cursor operator asks for no row past the row budget, so a refusal names the row that
passed it (6 under `max-rows=5`) rather than the end of a batch. An open cursor charges
its query text once instead of 16 times, so a LIMIT 1 over a BIND that forms 64 KiB
strings answers under a 1 MiB budget. A streamed ASK that fails on a budget keeps its
plan as far as it ran.

### Horn bounds settle an ontology after Tier D falls back

A classification whose bounded run of Tier D fell back and left axioms out now tries to
settle the whole ontology from Horn ontologies that bound it. A lower bound weakens each
axiom that is not Horn and an upper bound strengthens it by choosing one disjunct, the
Horn rules classify both in full, and a class or individual whose answers agree has its
exact answer. Tier D classifies the bottom-locality module of the classes left open when
that module names no individual, and a Horn run over the lower bound and that module's
hierarchy gives the answer, which reports `complete` with the new
`Stats::bounds_certified`, `bounds_runs` and `bounds_settled`. The bounds share the run's
memory limit and cancellation and take at most half of the time a deadline leaves. They
decline when no pick of a disjunct is consistent for the named individuals, which
roadmap item 1745 tracks, and the fallback's answer then stays as it was. The new
`Limits::bounds`, on by default, turns the step off.
A fallback that is already inconsistent takes the first lower bound's run only. The state
of each bound's saturation stays counted against the memory limit while it lives, with
the rows and types read beside it, and the reads of a union's common superclasses poll
the deadline and cancellation.
On `forge` at four threads with a 180-second limit, 322 of the 384 held-out and final
ORE 2015 DL inputs classify completely against 266 at `dc71e3d44`, 61 stay partial and
one times out. The bounds settle 55 of them, which give the same taxonomy and realization
at one and four threads under both expansion strategies. Konclude 0.7.0-1138 on `atlas`
agrees with all 55 on the taxonomy and on consistency, and on the named types of every
individual of 54. On `ore_ont_10929` it omits the asserted classes of 1,817 individuals,
and Sparkles's answer holds every type Konclude gives. A seeded test compares the bounds
with the unbounded run on 300 generated ALCHOIQ ontologies under two budgets. A fallback
whose bounds decline pays for their Horn runs, which took the 49 such inputs from 150 s
to 198 s in total on that shared host.

### The Horn rules take a minimum of any size, and a module's run a larger bound

The Horn rules unfolded `≥n r.C` into `n` successors and left a minimum above 64 out. No
Horn axiom tells two distinct successors from more, since a positive at-most restriction
has a bound of one at most, so the normalization now makes two successors for every
minimum of two or more. A minimum above 64 is taken, and one between 3 and 64 makes two
contexts instead of `n`. The answers are those of the earlier unfolding.
The datatype rule of the Horn tier held every body atom of a checker component in each
check, so a component with domains on more than 12 properties passed the checker's bound
on properties in every context and its data axioms were left out. A check now reads a
body atom `≥n d.R` only when an at-least atom of the check is on `d` or below it, since
no other such atom can be entailed or belong to a cover.
The run of Tier D on the module of the classes that the Horn bounds leave open takes four
times the default bound on derived conclusions. It is the last step of the certificate,
and the defaults are those of a first attempt that a cheaper run follows. A bound that
the caller set stays as it is, and the memory limit and the deadline do not change.
On `forge` at four threads with a 180-second limit, 325 of the 384 held-out and final
ORE 2015 DL inputs classify completely against 322 at `464ea5551`. `ore_ont_12653` and
`ore_ont_7712` take the rows of their modules, and `ore_ont_3816` is found inconsistent
through its data ranges. The 322 keep their taxonomy and realization bytes, the three
give the same answer at one and four threads under both expansion strategies, and
Konclude 0.7.0-1138 agrees with all three. A module whose run still passes its bound
costs up to four times the conclusions, which took the 46 inputs whose bounds decline
from 202 s to 207 s in total. Roadmap item 1748 tracks the modules and the Horn runs
that still pass a bound.

### Bounds for literals, datatypes and patterns outside the datatype checker

The datatype checker leaves out an axiom with a literal of a datatype outside the OWL 2
datatype map, with a datatype that is neither in the map nor defined, or with a
`pattern` facet, and the classification was then incomplete. The classifier now tries to
settle such an ontology from a lower and an upper bound that the checker reads in full.
A datatype without a definition is a set of values that no axiom fixes, as the Direct
Semantics reads it, and a literal of a datatype outside the map denotes some value, the
same for the same lexical form and datatype. The lower bound widens or empties such a
datatype by the polarity of each occurrence, reads an assertion of such a literal as
some value of its property and drops a pattern. The upper bound gives each datatype and
each literal one reading for every axiom and replaces a pattern by one string that it
matches. When complete runs of both give the same taxonomy and the same types, that is
the ontology's answer, and an ontology whose two bounds are the same axioms takes one
run. The new `Stats::shape_certified` and `Stats::shape_runs` report it, and
`Limits::bounds` turns the step off with the Horn bounds. The bounds run before the
ontology's own run and take at most half of the time a deadline leaves. An ontology
whose bounds decline pays for their runs before its own, which
[roadmap item 1750](docs/ROADMAP-DETAILS.md#tier-3-big-bets) tracks with the cases that decline. The
`el_classify` example reports an inconsistent ontology as complete beside SWRL rules it
passed over, since a rule cannot make inconsistent axioms consistent.

### Named data values are checked without the search over counts

The datatype checker decided every local problem by a search over counts of values by
type. On an individual with many asserted values the search first gave one value to
every property and then backtracked through each maximum of one, so `ore_ont_16632`,
with 17,415 data property assertions under 74 maximums of one, passed a 180-second
limit. A minimum over a range of exactly one value now names that value. The values
that a problem names, with the properties above theirs, are a model of the problem
exactly when they break no range, disjointness or maximum and reach every other
minimum, which the checker tests in polynomial time before it counts. The test has no
bound on the number of properties, where the search takes at most 12. A problem that
needs a value no atom names goes to the search as before. On `forge` at four threads
`ore_ont_16632` classifies in 0.16 s and is inconsistent, since one individual holds an
`xsd:integer` under a property whose range is `xsd:string`. `ore_ont_3816`, which left
24,998 axioms out for data checks past the search's bound, is inconsistent too, which
its first Horn lower bound now shows in 0.6 s.

### Insertion scans of the DL clause store leave the work bound to conclusions

The clause store of the OWL 2 DL classifier charged the work bound one unit for every 128
entries that an insertion's subsumption scans read past its first 128. The bound counts
derived conclusions and its defaults are sized from such counts, so the charge raised the
counted work of a run without changing what it derives. On `ore_ont_5303` of the ORE 2015
DL set the work on one thread rose from 739,258 to 1,309,894. The counting run of
`ore_ont_1853` reached 309,798 units where its rules charge 160,273, passed its bound of
262,144 and left the ontology's 92 disjunctive axioms out, and the rooted run of the
fixture `dl1324/part022-p01` without weighted clause heads passed the rooted bound. The
scans now check the run's bounds every 1,024 reads and charge nothing. `ore_ont_1853`
classifies in full again with the taxonomy it had before the charge, on one and four
threads with cautious and eager expansion, and `ore_ont_5303` counts 739,258 units. On
`forge`, `ore_ont_5303` classifies in 1,089 ms on one thread, against 1,292 ms with the
charge and 767 ms at `166174038`, whose store scanned without a meter. Roadmap item 1744
holds that remaining difference.

### OWL 2 RL property chains and keys of any length, and datatype subsumption

The `owl-rl` profile covers `owl:propertyChainAxiom` and `owl:hasKey` lists of every
length. Chains of two properties and keys of one or two keep a single join each, and
longer ones read their lists through relations, so the gap table that warned about
chains past three properties and keys past two is empty. The closure operators and
`owl:sameAs` compression stay on beside the relations, and compression rewrites every
column of a relation fact. Query-time reasoning specializes the chain and key rules to the
cells of their lists, keeps the demand tables across commits that touch no chain or key,
and caches the cells with the schema. A chain of four or more properties stores the paths
of its suffixes, and a key of three or more the pairs of instances that agree on its first
two properties. An XSD datatype range now entails the ranges of the datatypes that
contain it, the string types by their value spaces from `xsd:language` through
`xsd:NCName`, `xsd:Name` and `xsd:NMTOKEN` to `xsd:string`, and two integer ranges entail
the least integer types that contain their intersection, which the W3C cases
`WebOnt-I5.8-006`, `-008` and `-009` check. The limit of inferred triples counts triples
only, and relation facts have a bound of their own, four for each triple of the limit,
so the relations of `owl-rl` leave a run's count against `--max-inferred` as it was. The
count stays exact after `owl:sameAs` merges rewrite relation facts and a compaction drops
the dead ones from the indexes. Query-time reasoning's `maxDerived` counts relation facts
with the triples across a query's stages. The closure kept for the incremental cache
rebuilds its relation facts under the run's cancel flag and never holds more facts than
the cache's limit leaves, and a rule text that includes `owl-rl`
may still read a list and call `makeTemp` in a Jena rule. The rule
parser now resolves the relation declarations of an included rule set, and a rule text may
include `owl-rl` beside Jena rules. A query session compiles the Jena rules of the OWL 2
RL program as the profile path does and only its rules with relations as a program, and a
compile resolves each IRI of the rules once, so a cached `owl-rl` LUBM query counts about
21% fewer instructions than before the relations.

### Canonical XML literals at ingest

The lexical space of `rdf:XMLLiteral` is now the strict one of RDF Concepts 2004 §5.1,
which holds only content in exclusive canonical XML form with absolute namespace URIs,
so `"<a/>"^^rdf:XMLLiteral` is ill-typed in the OWL 2 DL literal check and
`"<a></a>"^^rdf:XMLLiteral` is well-typed. The RDF/XML reader is a patched copy of
`oxrdfxml` 0.2.5 in `vendor/oxrdfxml` that writes `rdf:parseType="Literal"` content in
its exclusive canonical form from the events it reads, keeping comments, processing
instructions and character references, so every loader and binding reads the same
term. An `rdf:datatype` literal keeps its lexical form, as it does in Turtle and
N-Triples. Content whose canonicalization fails, or whose canonical form would pass four
times its source plus 1,024 bytes, keeps the upstream reader's spelling. The
canonicalizer of values moved from `sparkles-owl` to `sparkles_ontology::xml_literal`,
and `sparkles_owl::datatypes` re-exports its value functions. The canonicalizer refuses
an append past its size bound before it allocates for it.

### The W3C OWL 2 RL test cases

`crates/sparkles-reasoner/tests/w3c_owl2_rl.rs` runs the 70 approved OWL 2 RL cases of
the W3C OWL 2 test cases against the `owl-rl` profile, with and without closure
operators. Of their 102 consistency, inconsistency and entailment verdicts, 97 pass, and
the test lists the other five with their reasons. One needs a reflexive property, which
OWL 2 RL excludes. The conclusions of the other four state no axiom to check, since they hold a class
expression outside any axiom or only annotations that the Direct Semantics ignores, and
the test counts them as unchecked rather than as passes. A diagnostic check that fails,
times out or stops before it finds anything makes a verdict an error, which the known
list cannot absorb, and the test pins the number of verdicts of each kind in both modes.
The suite found a defect in the `functional-literal-conflict` diagnostic, which compared
numbers with SPARQL numeric equality. It now compares them by their OWL 2 values, so
`+0.0` and `-0.0` of `xsd:float` are two values, `30` and `30.0e0` are values of disjoint
value spaces, and a functional property whose single value is `NaN` is no longer
reported as having two different values.

### OWL 2 QL rewriting covers the rest of the profile

The `owl-ql` query-time profile now answers through reflexive properties, inclusions with
`owl:Thing` on the left and data existentials on the left whose range is a datatype,
which it used to list as unused. A reflexive property or `owl:Thing` reads the individuals
of the stored facts, and a datatype existential filters the property's values by the
datatype's value space, so W3C's `New-Feature-ReflexiveProperty-001` passes. A triple
about an undeclared property, such as its `rdfs:subPropertyOf` or `rdfs:domain` triple,
is read as the inclusion it would state with a declaration. The rewritten patterns read
the stored facts of the named input graphs that demand derivation reads its premises
from, whatever the query's `FROM NAMED` holds and within the caller's graph policy, and
which variables may stand for an unnamed individual now follows the algebra's scopes
rather than the variable's name over the whole query. Rows left to unnamed individuals
are dropped by one anti-join, or by a `NOT EXISTS` per row when the index counts them at
less than a tenth of the rows that name more variables. A datatype existential reads
values, so `"5.0"^^xsd:decimal` counts for `xsd:nonNegativeInteger`, implies those of
wider datatypes, and reads them alike in the rewriting and its fallback. The fallback past `budget.maxUnion` derives with the
rules of the OWL 2 QL inclusions instead of the `owl-rl` program, so it reads no axiom
outside the profile and derives no fact of the RDF, RDFS or OWL vocabularies, and an
explanation under `owl-ql` derives with the same program. The axioms
are kept across commits that change no terminology triple of the input graphs, and a
commit that changes one runs the profile check again, which the status reports as
`checkedAt`. [OWL 2 QL rewriting](docs/API.md#owl-2-ql-rewriting) describes the
behaviour, and roadmap item 1740 follows what remains.

### Cache reuse across unrelated commits

The query result cache, the algorithm projection cache and RDFS on read with a graph
schema now reuse a value of an earlier commit when a bounded walk of the delta between the
two commits shows that no quad the value reads changed. A read of graph A that follows a
write to graph B, or to a predicate the read does not use, no longer recomputes its cached
subtrees, rebuilds its projection or reads the schema graph again. Concurrent readers of a
new state now build its RDFS schema once. A transaction's uncommitted view no longer reads
or fills the RDFS schema cache, which before could return or keep the schema of the
committed state under the same version. [Memory and caches](docs/USAGE.md#memory-and-caches)
describes the conditions and the memory each reusable entry keeps.

### Kept coverage of OWL 2 EL classifications that leave axioms out

A kept classifier that leaves axioms out, such as an EL-only run of the Gene Ontology,
keeps the coverage of its complete classes between edits. The retained coverage gives
the cold pass's answer only while it holds a bound on the cold pass's work, and it
charged each class whose module holds a left-out axiom every trigger edge of the
ontology, so on the Gene Ontology the bound passed the work budget and every edit ran a
failed retained build and then the cold pass. Such a class is now charged the length of
its own trigger list when that list holds an axiom that ends the cold extension, and
otherwise the trigger edges of the closure that the cold extension can reach in any
order. Each entity holds its share of the bound, and an edit takes the shares of the
entities it resets out of the bound before it extends their classes again, so the class
shares of the bound no longer grow with each edit. An edit that moves a dirty class later
in the class order, or takes it out of the order, extends again the dirty classes it
stopped. The cold run keeps the coverage it builds, which raises the retained estimate
of a classifier that covers each run as it ends, the library's default, for an EL-only
Gene Ontology run from about 122 MB to about 209 MB at the same peak. Dataset slots cover
after the run and keep no retained coverage.
`incremental_classify` reports the coverage pass, the first edit and the shape of each
edited axiom.

An edit that changes no exclusion and either only removes axioms or only adds axioms
whose triggers are neither in the base module's signature nor clean now keeps the status
of every clean class, since bottom modules only grow with the ontology.
Such a patch walks the whole affected closure, extends again only the affected classes
whose modules reach a left-out axiom, and no longer falls back to a pass over every class
when the closure passes a quarter of the entities. In a development measurement of 48
EL-only Gene Ontology edits, 37 kept the clean classes and 6 still extended every class
again, where 26 had before these changes. `incremental_classify --check` now also
compares the incomplete classes with a fresh classifier's.

### Fewer passes over every axiom in kept classifications

A kept classification whose last axioms held none outside OWL 2 EL, or none that may give
the datatype checker a component, and whose edit adds none, leaves out that pass over
every axiom. The comparison of a kept index with the last one asks the run's deadline
and cancellation after a share of the lists it reads instead of after a number of
expressions, and compares a long list in parts with an ask between two parts.

### Negative data upper bounds and disjoint data properties in rooted data attempts (item 1599)

A rooted Tier D data attempt now takes universal, maximum and exact data restrictions in
negative positions through the duals that an unrooted attempt uses, and
`DisjointDataProperties` over checker properties, which declined the rooted attempt before.
A disjointness of checker properties now asks a rooted-capable probe for the attempt as it
asks an unrooted one. The duals' clauses have an empty body, which holds at every term of
the rooted run, constants included, and their heads need no single value, so a component
that holds one takes the general clause enumeration rather than the generator for single
values. Sixteen new fixtures with HermiT 1.4.5 taxonomies cover each construct at a
constant and between classes, after an equality, through a subproperty and beside a data
key, and all of them classify complete with HermiT's answers, with counting and without it, at one thread
and at four. On the 56 data fixtures of item 603 the default rooted run now classifies 55
completely with HermiT's answers, where 22 were complete before, and gives no answer that
HermiT does not. The Kepler16b probes keep their answers, since their attempts decline for
another axiom that Tier D leaves out, as before.

### Deleting a dataset that failed to open

`DELETE /$/datasets/{ds}` and `Catalog::delete` now delete a persistent dataset that the
catalog keeps registered and closed because it failed to open, through the same staged,
journaled delete as an open dataset. Before, the HTTP delete answered `503`
`dataset-failed` and `Catalog::delete` returned `false`, and a create under the same name
failed with "is registered but closed; reopen the catalog to recover it" after every
restart. The HTTP delete is allowed only once startup has finished. A delete that fails
before its registry commit and puts the dataset's directory back leaves the dataset
refused as before. When the directory cannot be put back, or the registry commit is
indeterminate, the dataset is instead held under a recovery refusal until the next
restart. A dataset closed for recovery still needs a restart, and one whose `dataset.json`
does not match the identity that `config.json` records, or whose row records none while
its directory exists, is refused with `409` and removed by hand. `Catalog::delete_identified`
returns the identity of the deleted dataset, which the audit records of the server and
the `sparkles dataset delete` command now carry for a refused dataset too.

### Server and dataset configuration simplification

The store and engine flags are listed under *Store and engine options* in the help of the
commands that open a database or run a server, and are left out of `sparkles --help` and
of commands such as `ping`, `fmt` and `openapi`, which ignore them. Low-level flags of
`serve` (`--default-execution`, `--request-cpus`, `--no-warm-up`, `--no-code-prefault`,
`--idle-release-ms`, `--http-compression-level`, `--http-compression-algorithms`), the
eleven threshold, rate and partial-rewrite flags of automatic compaction, the global
`--wal-prealloc-kb` and `--no-group-commit`, `--outbound-block-private` on `serve` and
`mcp`, and the top-level `text-index`, `geo-index`, `vector` and `text-dict` commands are
left out of `--help` and still parse. The `default` memory profile shrinks its caches on a
host or container with less than about 8.3 GiB, down to the `small` sizes, and the
derived reasoning table cache follows `--memory-profile small` with 64 MiB. `serve`
watches its reloadable configuration files by default on Unix, now including
`--replication-config` and `--peer-roster-file`. `PUT /$/vector/{ds}/{name}` infers a
missing `dimension`, `POST /$/datasets` accepts `name` and `type` beside `dbName` and
`dbType`, and a new spatial configuration indexes W3C Basic Geo pairs.
Catalog conflicts answer with the codes `dataset-busy`, `dataset-closed`,
`dataset-recovering` and `dataset-files-exist` and no server paths. `sparkles index text
status`, `index geo status`, their `disable` operations and the local `index vector`
operations other than `create` refuse a path that is not a database instead of creating
one. `SPARKLES_NO_IN_PLACE`, `SPARKLES_IO_HINTS`, `SPARKLES_DEMAND_CLOSURES` and
`SPARKLES_GROUP_COMMIT` are documented as diagnostics. Roadmap item 1739 keeps the
full-text language default and the shape of the index admin APIs.

`sparkles serve --help` lists 37 fine-grained limit and tuning flags last, under
*Advanced: request and response limits*, *Advanced: memory, spill, and disk budgets* and
*Advanced: concurrency and background work*, and `sparkles serve -h` leaves them out. No
flag is renamed or removed. `--dim` of `vector create` is optional, as the Compatibility
section describes.

### Faster result serialization and single-parse small updates (item 1738)

Large SPARQL results spend less time in serialization. The Rayon tasks that decode a
cursor batch or an eager answer's chunk into TSV, CSV, JSON or XML wire bytes now also
render each whole row, so the writer copies rows instead of formatting each cell. A
cursor writer decodes up to eight batches at once ahead of the batches it writes, and a
batch sorts its term ids with a radix sort. Eager answers of 4,096 rows or more are
decoded in chunks, and a chunk's rows reuse one memory reservation instead of charging
the ledger per row. Response bytes are unchanged. Rendered rows hold a batch's output
bytes once more under an optional reservation, and decoding eight batches ahead holds up
to sixteen batches at once, as
[the optimizations guide](docs/internals/OPTIMIZATIONS.md) describes. A small SPARQL Update
over HTTP is now parsed once, and the same parse serves its run in place and its run on
the blocking pool after a busy writer.

### Asynchronous read replicas (F10 Phase 2a)

Sparkles adds single-dataset asynchronous read replicas on `main` under
[F10 Phase 2a](docs/specs/F10-replication.md#outcome). Datasets persist durable roles
(`primary`, `replica`, `demoted`) in format-1 `replication.json` with clean refusal of
unknown format versions and engine- and HTTP-level write fencing. Followers bootstrap from
verified primary captures with RFC 9530 `Content-Digest` piece checks or identity-verified
F05 backups, stream versioned `replication-record` envelopes chained by canonical SHA-256
`recordHash` values, apply commits in WAL-batched transactions with crash-recovery intents
and strict divergence checks, adopt generations online across bulk commits and history
gaps, synchronize and live-reload followed settings on `main`, and support cascading
topologies. Replication supports C12 `replication` endpoint bearer tokens, hot-reloaded
static mutual TLS peer allowlists enforced even without `--auth-config`, `minCommit` and
`Sparkles-Min-Commit` read waits with failover lineage verification, manual promotion
(`forkedFrom`) and demotion with crash-safe lineage updates, reseed retaining replaced
copies, monotonic `CLOCK_BOOTTIME` contact-age readiness drain,
`/$/health/primary|replica|read`, OpenAPI definitions, Prometheus `sparkles_replication_*`
metrics, read-only offline and online `sparkles replication` CLI subcommands, and
`services.sparkles.replication` NixOS options. Two-node NixOS VM acceptance (R17), quiet
Intel write-path benchmark verification (R18 / V7), and Phases 2b and 3 remain tracked
under item 66.

### Agent platform controls and Demo 2.1 live cross-surface integration (item 462)

Sparkles adds three [C33](docs/specs/C33-agent-platform-controls/SPEC.md#outcome) MCP platform controls and live cross-surface integration over the [Demo 2.1 fixture pack](testsuite/memory/agent-memory/README.md):

* **Approval queue for `sparql_update`.** Per-agent `sparqlUpdates: "review"` in `memory.json` redirects MCP `sparql_update` writes (SPARQL Update or RDF Patch) on `main` to the scratch review branch `proposals.{agent}.updates`, returns `reviewRequired`, `reviewBranch`, and `notice`, surfaces the pending branch in `/$/memory/{ds}/inbox` and `sparkles://{ds}/memory/review`, and commits nothing to `main` until a reviewer merges it. Dry runs report the policy without creating a branch.
* **Branch handoff between principals.** The `handoff_branch` MCP tool (in the `admin` profile) and `PATCH /$/branches/{ds}/{name}` (`sharedWith`) let a scratch branch creator or dataset branch administrator share a scratch branch with up to 16 reviewer principals, notify recipients via `sparkles://{ds}/branches` (`handedOff: true`), and allow recipients to merge or delete the branch within their own grants on the target branch.
* **MCP data-change resources.** Resource URI templates `sparkles://{dataset}/graphs/{graph}`, `sparkles://{dataset}/entities/{iri}`, and `sparkles://{dataset}/queries/{query}/results` support `resources/read`, template completion, and `subscriptions/listen` (`notifications/resources/updated`) under caller graph grants without emitting notifications for commits confined to hidden graphs.
* **Demo 2.1 live integration and concurrent branch-creation fix.** Live HTTP, MCP, and auth integration tests (`crates/sparkles-server/src/http/router_tests/mcp/demo21.rs`) and `--live` modes in the CLI, Python, and TypeScript walkthrough harness verify evidence lifecycle parity, role-scoped visibility, hidden-vs-missing equivalence, approval queues, branch handoff, data-change subscriptions, and protected v2 ontology migration with atomic inverse RDF Patch rollback. `Store::create_branch_checked` now holds `BranchSet::opening` across table registration and branch-directory creation so concurrent `branches()` scans cannot race with atomic branch directory rename.
* **Format.** `memory.json` advances to format 5 (stamped lazily only when an agent sets `sparqlUpdates` to `"review"`) and `branches.json` advances to format 7 (stamped lazily only when a scratch branch carries a non-empty `sharedWith` list). Older readers refuse unknown newer format versions cleanly without modifying disk.

### Isolated forge confirmation of cursor BIND reuse admission (item 293)

An isolated quiet forge run timed landed merge commit `ffac23471` against its first parent
`944f62c4f` across the 13.32M-triple BIND reuse matrix (`scripts/gen-bind-reuse.py`) with
matched release binaries built on wally, keeping roadmap item 293 open. Every arm and rerun
returned identical sorted TSV answers with zero errors after a 99.69%-idle preflight check. All
three one-thread cells (`one-control`, `one-candidate` and `one-candidate/rerun`, covering 84
cheap and 2,048-row streaming queries on server CPU 2 with user-space spinners) passed
`scripts/nsc-bench-summary.py` validity with same-binary spreads of 2.46%, 2.64% and 2.01% and
server-process speeds of 0.9967 to 1.0103. After the valid 12-round × 16-request rerun of all 59
flagged queries, 15 dense inline integer (`int-*`) queries failed the 1.10× gate at `1.1144×` to
`1.1595×` (`+19.8` to `+4,619.6 µs`, control `0.9926×` to `1.0051×`), and 44 additional queries
recorded confirmed real costs below 1.10× (14 `date-*` at `1.0364×` to `1.0585×`, 14 `iri-*` at
`1.0227×` to `1.0392×`, 13 `str-*` at `1.0187×` to `1.0329×`, two `join-str-unique-*` at
`1.0195×` and `1.0238×`, and `sha-sustained-skew-2048` at `1.0290×`), each added to item 1319's
ledger in the X14 Outcome. Nine one-thread queries ran faster (`0.9293×` to `0.9939×`), 16 read
as noise, and 14 sub-0.3 ms queries missed X14's numerical threshold. All four multi-thread
`SPIN=0` arms (`all-control`, `all-candidate`, `eager-control` and `eager-candidate`) failed the
3% same-binary spread diagnostic (`13.57%`, `13.03%`, `18.59%` and `18.09%`, with
`eager-candidate` process speeds also outside 5% at `0.9574` to `1.0874`), skipped their reruns
under `--check`, and remain inconclusive diagnostic observations (`all-candidate` 0.8660
execution geomean across 166 queries; `eager-candidate` 1.0075 across 78 queries). See the
[synthetic results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#isolated-cursor-bind-reuse-confirmation-of-ffac23471-against-944f62c4f)
and the
[isolated run record](docs/benchmarks/synthetic/runs/2026-12-02-bind-reuse-293-forge-ffac23471/README.md).

### Sub-0.3 ms Intel gate and 12-thread spread diagnostic for item 534

A sub-0.3 ms Intel gate run on quiet `atlas` (unmodified `scripts/x08-gates/latency.sh`
`--base --tip` without `--force`, twelve `A,B,B,A` rounds of 200 requests, paired `wally`
`nix develop` release builds of `5369883f` and `fbe62c12` with
`MBX_LEARNED_INCREMENTAL=false`, identical compilers and `build-config` JSONs, both orders
combined via `combine.py`, same-binary control, and untimed plus 316,800 timed native JSON
answer digests per mode across all eleven stage-4 sub-0.3 ms queries including
`predicate-subjects`) returned identical answers in every mode (`99.70%` to `99.80%` idle
preflights, `0.00%` steal). One protocol difference from X14's plan applies: unmodified
`latency.sh --base --tip` loads separate stores per binary in `tip-second` and `tip-first`
and applies `SHARE_STORE=1` only to `same`, whereas X14's plan specifies both builds
sharing one store; these timings are retained with that store arrangement disclosed.
Streaming execution passed all eleven queries (`0.9045` to `0.9978`, upper 95% bounds
`0.9257` to `1.0044`, −3.25 to −0.12 µs), resolving the earlier short-sample `subquery-agg`
miss (`0.9960`, −0.66 µs) and passing `predicate-subjects` (`0.9856`, −0.12 µs). Default
execution passed all eleven queries (`minus` `0.8080`, −50.18 µs; `subquery-agg` `0.9878`,
−2.01 µs; `predicate-subjects` `1.0025`, +0.02 µs; sub-15 µs queries within +0.02 to
+0.24 µs). Eager execution passed nine queries and failed two: `path-plus` (`1.0501`, 95%
interval `1.0319` to `1.0642`, +0.59 µs) and `types-grouped` (`1.0736`, 95% interval
`1.0542` to `1.0833`, +0.57 µs), while eager `minus` (`1.0104`, `1.0079` to `1.0136`,
+3.82 µs) passed X14's 1.02 upper bound while recording a real small cost. Targeted
hardware instruction counts on the paired binaries returned zero flags (`verdict: clean`)
on eager `path-plus` (`1.0013` instructions, `0.997` CPU time), `types-grouped` (`1.0002`
instructions, `0.999` CPU time) and `minus` (`1.0001` instructions, `1.005` CPU time).
Seven controlled same-binary multi-thread streaming runs on quiet `atlas` (`curl` and
persistent clients, no spinners, six-P-core and twelve-CPU `SCHED_IDLE` spinners, and a
six-thread non-SMT P-core control) all failed `scripts/nsc-bench-summary.py`'s 3%
same-binary spread bound (`9.7%` to `25.2%`); that conclusion is limited to those seven
tested configurations and does not establish an underlying cause or rule out untested
configurations. Roadmap item 534 stays open for the two eager sub-0.3 ms misses,
reconciliation of the harness store arrangement with X14's plan, valid multi-thread
confirmation, and item 1680 resolution or maintainer decision. See the
[synthetic results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#sub-03-ms-intel-gate-and-12-thread-diagnostic-for-fbe62c12)
and the
[sub-0.3 ms gate run record](docs/benchmarks/synthetic/runs/2026-12-03-sub300us-gate-atlas-fbe62c12/README.md).

### Isolated atlas evidence for the streamed response hand-off (item 534)

An isolated quiet `atlas` comparison of `fbe62c12` against its first parent `5369883f` at
1.05M triples in native JSON archived valid one-thread timing, separate default-route and
explicit-streaming probes, and one-thread user-space hardware instruction counts, while
leaving roadmap item 534 open for valid twelve-thread timing confirmation, an adherent X14
sub-0.3 ms Intel gate run, and resolution or acceptance of the confirmed one-thread costs
in item 1680. All three primary one-thread cells passed the 3% same-binary spread
diagnostic (2.3%, 2.6% and 2.8%) and returned identical sorted TSV answers across all 31
queries (and across all 10 exercised queries in the focused and rerun cells), while
recording 28 slower observations across 13 queries under the repository's real-cost
classification (including streamed `expr-agg-arg` execution at `+11.1 µs`, with no
detected wall-time cost on the three earlier `dcdf4726` streamed leads). A shorter
diagnostic 12-round × 50-request streaming rerun (`1t-sub300us-streaming`, omitting
`predicate-subjects`, `validity: null`) met X14's numerical thresholds on `subquery-agg`
(`0.9950`, upper 95% bound `1.0079`, −0.8 µs) and ran the other nine tested queries faster
in execution time, but does not satisfy the specified X14 sub-0.3 ms Intel gate. Both
twelve-thread passes failed validity (same-binary spreads 12.4% to 14.3% in pass 1 and
8.7% to 10.8% in the rerun, with streaming process speeds also outside 5%), leaving the
twelve-thread streamed wall-time ratios (combined pass-1-plus-rerun geomean 0.9414; pure
pass 1 0.9407), default-mode differences (91.5 to 157.0 µs lower across the selected
pass-1-plus-rerun values on the four predominantly in-place queries, with pass-1
`group-avg` at 172.5 µs) and twelve-thread streamed-lead retests inconclusive.
Separate default-route probes recorded 24 steady `eager-whole` queries, two
`eager-streamed`, `export-500k` `cursor-streamed-or-handoff`, and four queries moving
predominantly to `cursor-in-place-whole` (`minus` 10/10, `expr-agg-arg` 9/10 in-place and
1/10 eager, `group-avg` 8/10 in-place and 2/10 pool at 12 threads and 10/10 in-place at one
thread, and `expr-bind-group` 10/10 in-place at 12 threads and 9/10 in-place and 1/10
eager at one thread), while the explicit `execution=streaming` probe verified early chunked
commit and disconnect cleanup polled within a 10-second deadline (no disconnect-to-cancellation
latency recorded). One-thread hardware instruction counts across 20 queries in all three
modes (kernel instructions unavailable) showed zero instruction-increase flags, five
unambiguous decrease flags, one bimodal (`B`) downward flag on `count-all` streaming
(inconclusive pending rerun), a typical two-context-switch decrease on single-batch
streaming samples (`7.00` to `5.00`), and 0.50 to 1.50 fewer context switches on the four
predominantly in-place default queries. The confirmed one-thread costs, unresolved
diagnostic points, and earlier `5369883f..dcdf4726` observations (with `fbe62c12..dcdf4726`
as an unmeasured candidate range) stay under item 1680. See the
[synthetic results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#isolated-confirmation-of-fbe62c12-against-5369883f)
and the
[isolated run record](docs/benchmarks/synthetic/runs/2026-12-02-streamed-response-atlas-fbe62c12/README.md).

### Replication and high-availability design specification

[F10 §13](docs/specs/F10-replication.md#13-replication-and-high-availability-design) resolves
open questions 15 through 23 for Phases 2a, 2b and 3, completing roadmap item 280 while
implementation remains tracked under item 66. The specification defines single-writer
topology with horizontal sharding kept out of scope, mutual TLS peer enrollment and
membership-bound custody, identity-preserving family captures and continuous archiving,
strict-default synchronous cohort quorum with dual-sided epoch fencing, authority-fresh
read routing, follower lifecycle rules for derived indexes, F11 encryption and C26 durable
jobs, Kubernetes deployment, and staged verification gates V1 through V7.

### Explicit inference materialization

`sparkles infer run` materializes inferences with the existing profiles, graph inputs
and incremental updates. Add `--check` to check for inconsistencies after materializing.
The original `sparkles infer` flags remain available, including the check-only form.

### Backup repository commands

`sparkles backup repo` groups repository management with the backup commands.
`sparkles repo` also accepts the same subcommands and options. Both spellings use the
same configuration, reports, and exit statuses.

### CLI help and explicit mapping commands

`sparkles --help` groups commands by task, and `sparkles serve --help` groups options by
purpose. The usage guide summarizes command exit statuses for scripts.

`sparkles map render FILE` reads mapping sources and writes RDF to standard output or
`-o FILE` without opening a Sparkles store. `sparkles map apply NAME` runs a stored
mapping into the target given by `--loc DIR` or by `--server URL --dataset NAME`. Its
`--dry-run` option is local only and reports generated rows and quads without submitting
a write. It refuses a missing, partial or second target and the file output options with
status `2` before it opens a store or sends a request. Both commands share the code of `map run`,
which keeps its options, its choice of action by the presence of a target, its output and
its statuses. No `map` command reads `SPARKLES_SERVER` to choose a target.

### Explicit SHACL validation

`sparkles shacl validate` checks a database or data files against a shapes graph. It
accepts the same options and returns the same report and status as the original
`sparkles shacl --shapes` form. Use `sparkles shacl parse` to convert shapes files.

### Local update previews

`sparkles update --loc DIR --dry-run` previews a SPARQL update on an existing
database or branch. It runs startup recovery and takes the normal writer locks,
then runs the update through validation and storage admission and rolls back the
candidate. `--format json` selects the C15 document and `--changes N` lists up to
10,000 changes. A no-change preview exits 0 and an admission refusal exits 1.

### One default OWL 2 DL classifier

Classification now selects counting, rooted rules and datatype attempts from the ontology.
The Rust classifier limits and benchmark examples drop their old mode switches. Use
`--el-only` for ELK parity and the existing expansion and resource controls to configure
a run. Bounded retries still report excluded axioms and return partial results when
requested (roadmap item 1430).

### Kept classification across restarts

Persistent datasets now persist their kept OWL classifications across restarts under
`<store-root>/kept-classification/` in version 1 of the `SPKCLSF` binary format
(`kept-classification` in `crates/sparkles-core/src/formats.rs`, roadmap item 1495).
Writes stream through a SHA-256 digest into a temporary file, sync and rename atomically
into place, and refuse to overwrite files carrying an unknown format version. Each of
item 590's four `(assertions, el_only)` slots has its own file pinned to the
dataset family UUID, bound store or
branch UUID, generation name, commit sequence, quad count, delta vocabulary length floor
and normalized input scope. After a restart, kept reads, named-class DL queries and
`classify` calls reload the persisted snapshot lazily under caller memory limits or the
dataset `QueryPool` within the 1 GiB retention cap, checking cancellation and deadlines
while decoding and validating the taxonomy structure. Unknown newer format versions are
refused with `Error::Unsupported` without modifying disk, while corrupt files degrade to
a cache miss and commit-mismatched snapshots preserve `Mismatch` (`staleCommit`) at head
and `Available` at the pinned commit. On server startup, automatic classification checks
for an eligible succeeded checkpoint covering the head and skips redundant classification
when the matching kept result is available. On `atlas` (8 threads, 5 rounds), kept reads reload
in 15.71 ms on GO (50.3x faster than cold `classify`), 78.99 ms on ChEBI lite (36.2x) and
110.62 ms on a 370,001-class SNOMED-scale synthetic EL ontology (40.9x) with exact
taxonomy parity. See the
[kept-classification reload measurements](docs/benchmarks/el-classification/RESULTS.md#kept-classification-reload).

### Incremental native DL classification

Incremental OWL 2 DL classification now keeps contexts across Horn ontologies
with individuals, keys, universal properties (`owl:topObjectProperty`) and data
restrictions, across unrooted counting disjunctive runs under both cautious and
eager expansion, and across `tierd_data` data attempts under default counting
(roadmap item 753). Horn runs with individuals reuse EL dependency tracking
(`ElDeps`, conditional worlds, key merges and inline `HornSt::real_parent`
chains across static and dynamic contexts) and coordinate assertion edits with
item 590's `KeptAssertions` and item 589's durable and automatic `classify`
jobs. Unrooted counting and `tierd_data` runs verify counting-table,
data-attempt and pending-queue equality and fall back cleanly to fresh
classification on rooted runs, counting or property table changes, universal
support loss or passed work bounds while preserving budget, cancellation and
deadline enforcement. `examples/incremental_classify.rs` adds `--eager`. In
approximate development measurements on Boat worker `bx_z8s55a5v` (`crates`
tree `325f4dfd`), 120 removals matched fresh taxonomies and exclusions, and
120 returns matched the initial cold taxonomy. Relative to the fresh removal
median, kept small edits run 9.25× to 26.7× faster on the Horn workload with
individuals, keys, universal properties and data restrictions, 2.16× to 5.74×
faster on unrooted counting ALCHIQ, and 1.84× to 2.85× faster on the
`tierd_data` counting workload. Retained classifier memory stays within 0.4%
of cold. Counting peak memory rises by 6,995 bytes under cautious expansion
and 1,035 bytes under eager expansion. See the
[comparison](docs/benchmarks/el-classification/RESULTS.md#incremental-native-dl-classification)
and the [Atlas confirmation](docs/benchmarks/el-classification/RESULTS.md#atlas-confirmation)
under item 1725. Atlas matched all 150 removals and 150 returns, including
same-tier rebuilds, and confirmed latency and memory results on the three
generated workloads. On OWL 2 EL, the [ELK incremental parity gate](docs/benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk)
(item 793) passed all 5,400 strict comparisons across 300 cases (298 ORE 2015
EL files, GO 2026-07-26 and ChEBI lite 256) with 600 of 600 Sparkles edit and
restore phases incremental, and recorded matched-host Atlas timings against ELK
0.6.0.

### Proof extensions and locality and domination repairs for rooted selection

Extended the completeness proof for the repaired ground-body selection and non-root
ground-body cut of rooted OWL 2 DL classification with Lemmas L7 through L13 (roadmap
item 1220), relative to item 804's stage-of-facts model construction for uncut empty-body
clauses. The new lemmas prove transitive marker propagation and constants-only multi-hop
Pred (preserving constants-only shape with enlarged residues) alongside single-hop
local-calculus preservation, productive-trigger discharge and `register_body`/`rpred_c` root
producer delivery for bodies already in `M(I_0)`, restricted outside `f_e(u)` replacement
for false-residue constants-only Origin A and C cases, counting lifting with maximal-pivot
recovery at `u↓`, Join discharge to `S_0` and unblocked reverse query Eq once an active
maximal `x ≈ u↓` producer is available, two-role reused named contexts, and `S_0` discharge
for rooted-edge Eq and Factor in query and root contexts. Multi-context model-fragment
lifting for outside non-`pred_ready` residual heads, body-side lifting for clauses derived
from excluded non-productive or congruent ground triggers, outside-origin residual and
producer induction across Origins A, C, and D, and ordered Eq and Factor pivot recovery in
query contexts and over `f_e(u_0)` remain open in item 1220. Falsification checking also
uncovered and repaired three calculus defects: `dl_rules::local_in` keeps selected equalities
mixing `x` or `y` with `f_e(u)`, inequalities over `x` or `y`, reflexive role atoms
`r(x, x)` and `r(y, y)` (where raw `r(y, y)` is omitted by `Rooted::over_y` while
`diagonal_literal` normalizes registered `SelfLoop` roles to `pred_ready` `Self_s(y)`), and
`diagonal_literal`-normalized `SelfLoop` and `self_atoms` `Atom(d, X)` local in `dl_eq`
(where `r(x, x)`, diagonal atoms over `x`, and inequalities are eligible `Eq` targets and
`Factor` acts on pairs of equalities); `dl_rules::has_dominated_local_head` prevents `gbody`
and `sel` from deadlocking clauses whose maximal `no_xy` atom or role dominates a
non-`pred_ready` literal over `x`, `y`, or `f_s(x)` under `Rooted::gt` symmetrically across
arrival orders on participating alternatives in `dl_eq`, `hyper_at` (including 2- and
3+-body `dx.by_body` partners), `hyper_roles`, `on_role`, and pure-ground counting in
`dl_root/count.rs` (`on_max`, `on_filler`, `on_self_filler`, `Maximum::apply` with
eligible-subset and per-subset product payload accounting, and `Maximum::product` with
disjoint uncut/domination products and ground-restriction-aware pruning in
`Found::ground_products_in`), with metered head and product-selection scans; and
`Clause::maximal_rooted` prevents an `over_y` atom from hiding a non-`pred_ready`
inequality `x ≉ y`. Direct rule-level falsification tests compare cut and uncut controls
across arrival orders for `dl_eq`, unary, binary, and 3-body `hyper_at`, `on_role`,
`hyper_roles`, `on_max`, `on_filler`, `on_self_filler`, competing-subrole pruning, and
`over_y` vs `x ≉ y`, alongside separate default-cut tests for disjoint empty-body
domination queuing, counting eligible-subset and payload-multiplier hard bounds, metered
domination and product-selection scans with refusal checks, injected-pivot checks, and
told-denial checks, plus eight HermiT-verified targeted fixtures.

### Rooted redundancy elision and pure top-universal indexing

Rooted OWL 2 DL classification adds three sound redundancy reductions (roadmap item 1284)
while leaving unrooted runs and ordinary Horn coverage unchanged. `dl_rules::process`
elides self- and partner-subsumed `Disj` and `Conj` conclusions when a live stored premise
survives `derive`'s simplification unchanged. `Index::build` collects pure top-universals
reachable from `owl:Thing` into `top_pure_univ`, `top_emit` and `top_alls` under its
cooperative stop and scratch-admission budget so `dl_root::init`, `hyper_at`,
`hyper_roles`, `univ_to_const`, `univ_from_x` and `on_role` avoid storing per-constant
ground pure top-universal units and apply `dx.top_alls` selectively across matching
superroles on eligible constant role premises under cooperative metering. Rooted
`hyper_clause`, `unfold`, `told`, `conj`, `univ_over`, `all`, `sub` and `pred` also skip
held-head and body-head tautologies before conclusion admission while preserving
test-context denials and sharing a cooperative polling cadence across posting lists and
replay passes. On Boat worker `bx_pf8y6tj5`, `ore_ont_15803` drops from 3,778,885 to
381,444 DL work units (−89.9%) with HermiT's exact taxonomy on one thread and four eager
threads, `ore_ont_5857` drops from 510,055 to 328,683 (−35.6%), `ore_ont_5184` with shared
switches drops from 430,437 to 300,452 (−30.2%), and on the diagnostic uncounted route
`ore_ont_10006` (432,512) and ablated `ore_ont_5502` (232,574) now finish below 524,288 DL
work units even without opt-in switches. See the
[development results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/el-classification/RESULTS.md#rooted-redundancy-elision-and-pure-top-universals-on-development-files).

### Subsumers in the Horn rules with individuals

The Horn classifier enables the rules measured at levels 5 to 8 of the former
`SPARKLES_HORN_RULES` switch to eliminate
avoidable subsumers and repeated sends on assertion-heavy ontologies (roadmap item 1620).
Direct non-premise `owl:Thing` at-most restrictions are stored once on the index
(`HornIx::top_atmost`) instead of copied into every context, range inverses reuse
equivalent or covering negative `∃r.⊤` entries, non-automaton negative existentials drop
their duplicate direct `b.exist` entry beside `∀r⁻.e`, and R3 skips sends to nominal
successors already covered by R4 or an earlier real flush. On `ore_ont_4510` on one thread,
conclusions drop from 1,690,752 to 1,431,073 (−15.4%) and per-classification instructions
drop by 7.6 to 9.3% across the four assertion-heavy ORE 2015 DL files, with 0.885 to 0.924
times the base classification time on one thread and 0.911 to 0.963 on four on a Boat
worker, and 0.764 to 0.921 times on one thread across six further affected development
files. Exact taxonomy parity holds across all 205 ORE 2015 DL development files that
classify within 5 GiB, `ore_ont_7192` at 13 GiB, GO, ChEBI lite, 900 generated Horn
ontologies and all 2,714 valid test fixture input pairs, while both builds identically
reject `ore_ont_9881` and the 5,036 invalid or reference fixture pairs. See the
[measurements](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/el-classification/RESULTS.md#subsumers-in-the-horn-rules-with-individuals).

### Rooted runs omit stably subsumed conclusions before derivation

Rooted OWL 2 DL runs without counting check each context's live clause store before
deriving single conclusions, partial fold unions, ground product choices and equality
rewritings, and omit candidates already subsumed by a derivation-stable live non-marker
clause (roadmap item 1435). Unmodified empty-body root clauses carry `from_root`
provenance so promoting contexts reuse them safely, with shared root units also setting
that flag through `unit_fact` outside promoting contexts and when pruning is disabled.
Skipped subsumption checks and cached equality skips bill one unit of counted Tier D work
per 128 reads so bounded fallback remains responsive, except that hits on empty-head
subsumers contribute a fixed one-read debit independent of the denial index.
`SPARKLES_ROOTED_SUBSUMED=0` disables the rule. On
`s1-g1-112` with shared facts and merging on Boat `bx_dc4ft2az`, traced conclusions fall
from 291,963 to 24,508 (-91.6%), counted work falls from 292,638 to 93,569 (-68.0%) with
matching stored counts (21,975) and HermiT parity, five-run medians improve by 13% on one
thread and four eager threads, and 4 to 12 more generated ontologies finish within
524,288 units of counted work. See the
[measurements](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/el-classification/RESULTS.md#pre-derivation-subsumption-pruning-in-rooted-runs).

### Cheaper probes for universal-property cases

The opt-in `SPARKLES_ROOTED_TOP_CASES=1` route now folds constant universal-property
expressions and tautological axioms before collecting case goals, retains cheap named
equality splits before expanding universal-property cases, shares single-case hub-free
rewrites directly onto named equality splits, and allows equality-split child branches to
fall back to universal-property cases while preserving their branch partition and
disequalities (roadmap item 1500). Completed Horn and OWL 2 EL universal-property leaves
now also run cleanly after a sibling branch's merge restart, fixing 11 panics on generated
ontologies. On Boat `bx_eedvgwb6` comparing candidate `crates` tree `dd11a426` against `99691a71`,
`s1-g1-049` drops from 311,066 to 72,401 conclusions on one thread (322,000 to 76,149 on
four), `s2-g2-153` drops from 434,215 to 271,362 (435,324 to 272,112 on four),
`s2-g2-156` drops from 265,554 to 17,481 (278,562 to 18,153 on four), and `s2-g2-209`
drops from 90,243 to 18,459 under an 8,192 probe while staying at 16,203 at the default
probe. Across the full unfiltered public cohorts, all 36 work-bound targets, 447
in-fragment generated files (446 exact HermiT matches plus `s2-g2-150` matching `tc=0` in
both normalized taxonomy and raw taxonomy bytes), 50 `shoi` and 76 `dl1061` fixtures
complete on one and four eager threads with exact HermiT parity across every previously
exact input and all 11 recovered baseline panics. See the
[comparison](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/el-classification/RESULTS.md#universal-property-cases-in-rooted-classification).

### Rooted classification by default in OWL 2 DL

OWL 2 DL classification runs rooted by default (roadmap item 823). `Limits::default()` sets
`rooted`, and the library, HTTP server, CLI and bindings take that default. Disjunctive
ontologies with individuals, nominals, assertions, object-property keys or the universal
object property now enter the rooted disjunctive rules automatically instead of leaving
those axioms out, falling back when an attempt exceeds the rooted conclusion bound, while
simpler eligible inputs with individuals can still finish in the OWL 2 EL or Horn tier.
Setting `rooted: false` or `SPARKLES_ROOTED=0` restores unrooted classification for
differential comparison until item 1430 consolidates the switches, and `el_classify` and
`incremental_classify` accept `--no-rooted`. Default rooted runs keep
`AttemptProvenance::OriginalDefault`, preserving named-domain top-property projection (item
663) on the default path. On Boat worker `bx_azx7qhs7` (release `el_classify` built from
`65d0e0e2`) across the 206 readable unsealed ORE 2015 DL development files, five files
(`ore_ont_10321`, `ore_ont_10362`, `ore_ont_15803`, `ore_ont_5857` and `ore_ont_9904`) become
complete and zero lose completeness. Across the 96 HermiT 1.4.5.519-completed development
files with individuals or changed answers, all 49 complete Sparkles runs match HermiT
exactly (65 of 96 exact overall including partial runs) with zero unsound extra
subsumptions, zero extra unsatisfiable classes and zero false inconsistencies across all 96.
Across 3,040 fresh generated fixtures (seed `8232026`), all 2,554 complete Sparkles runs
match HermiT 1.4.5.519 exactly (2,891 of 3,019 exact overall including partial runs) with
zero unsound extra subsumptions, zero extra unsatisfiable classes and zero false
inconsistencies across all 3,019 HermiT-completed cases. All 361 EL runs across `ore-el`, development EL files, `go.ofn` and `chebi_lite.ofn`
produce byte-for-byte identical taxonomies. Quiet Intel `atlas` ABBA qualification of the
landing binary (`fdf32b0b`, binary SHA-256 `89c2f0f74ecdf4e0`, six rounds per cell) clears
seven of ten EL benchmark cells within the Intel noise floor using an allocation-free,
cooperatively polled pre-planner EL and rewrite-trigger scan, leaving `+0.67%` to `+0.72%`
small costs on `ore_ont_1559.owl`, `ore_ont_3524.owl` and `ore_ont_13482.owl` at one thread
tracked under item 1690 alongside ORE 2015 DL development timing confirmation on `atlas`,
while item 1691 tracks the cost of failed rooted attempts and rooted setup on development
files.

### Kept classification with assertions (item 590)

Datasets now retain unrestricted classifications with `assertions: true` alongside
terminology-only runs across four independent `(assertions, el_only)` slots under the
shared 1 GiB retention cap with LRU eviction. Assertion-inclusive slots track exact
streamed assertion multiplicities under memory admission, compute assertion deltas from
the commit log with automatic full-scan fallback, reuse cached terminologies across
assertion-only commits, and pass guaranteed-distinct axiom slices to `Saturation` so
incremental EL normalization and index patching skip the O(N) duplicate scan. EL
DL-query instance retrieval reuses the kept assertions slot,
`GET /$/ontology/{ds}/classification` accepts an `assertions` selector, and durable and
automatic `classify` jobs support `assertions` in their payload and checkpoint.

### EL classifier code layout and four-element list checks

The OWL 2 EL and Horn classifier now separates its EL and Horn saturation workers from
the disjunctive worker, keeps cold `WorldSink` Horn rule instantiations in ordinary
`.text`, places hot saturation and index functions in `.text.sparkles_sat` and
`.text.sparkles_idx` with 4 KiB input-section alignment requested on Linux x86-64 and
AArch64 under `sparkles-owl`'s single codegen unit, and checks small subsumer lists four
elements at a time in 128-bit SIMD registers instead of eight. On `forge`, GO classifies
6.2% faster on one thread with 9.4% fewer user-mode instructions and stays within 0.30%
across cold-code perturbations in the disjunctive worker, `dl_rules::drain` and
`WorldSink`, closing items 722 and 1288, keeping item 1224 open for its four-thread
`ore_ont_13482` closure criterion and matched historical build comparison, and tracking
`ore_ont_13482`'s one-thread layout cost in item 1695.

### Real-time co-editing in the Ontology Workbench (item 629)

The Ontology Workbench supports live editor presence and concurrent axiom-level merging
for one entity. `/$/ontology/{ds}/coedit/presence` and `/$/ontology/{ds}/coedit/stream`
track active editors per branch, graph and entity with branch-ID isolation, read/write
and graph authorization, masked delta recomputation under graph, triple and evidence
restrictions, global and per-principal caps, delta byte budgets, heartbeat TTL expiry,
access revocation checks and clean shutdown drain. `POST /$/ontology/{ds}/axioms`
accepts opt-in `merge`, `ifHead` and `entity` to plan non-conflicting concurrent edits
lock-free across the write's mutation scope, verify the opened head under the writer lock,
and return `diff`-scoped remote lists or `409 coedit-conflict` with a deterministic
conflict report. The Workbench UI displays active co-editor presence badges, applies
non-conflicting remote updates live without unmounting unsaved drafts, keeps Browse and
non-frame previews on strict `If-Match`, and offers conflict resolution controls to
review on the latest commit or reload.

### Vocabulary governance and change requests

A governed vocabulary puts one protected release branch of a dataset under editor,
reviewer and approver roles, set with `PUT /$/vocabularies/{ds}/{id}`. The branch then
takes merges only through change requests that enough approvers other than the author
approved at the source's current head. The requirement is kept in `branches.json`, which
a build with a governed branch stamps format 6, so every merge surface refuses other
merges with `403 change-request-required` and older builds refuse the dataset. Editors
open requests with `POST /$/change-requests/{ds}`, reviewers comment and ask for changes,
and an approver merges an approved request with
`POST /$/change-requests/{ds}/{id}/merge`, which is bound to the approved head and both
branch incarnations and meets the branch's gate suites. The merge checks the approvals
and the caller's role again as it records its intent and runs to its end when the client
goes away. Every change needs write access, approvals through `group:` and `role:`
entries count only while the membership can be read again, and records are kept by
dataset identity in `governance.json` format 1 in the data directory. A server without
authentication governs no branch, and a persistent server refuses to govern an in-memory
dataset. Branch requirement changes serialize across vocabulary writes, deletions,
keep-identity restores and server startup, while new-identity in-place restores reclaim
the retired identity's records. Non-terminal events reserve the final event slot and
1 KiB per open request below the 16 MiB file ceiling for terminal merges and rejections,
merge reconciliation checks release-branch ancestry against the admission baseline,
deleted branches preserve historical read grants, and both `POST /$/merge/{ds}` and
`POST /$/change-requests/{ds}/{id}/merge` reject non-boolean `dryRun` values with
`400 invalid-merge`. The workbench's Change requests page lists and reviews them. This
completes roadmap item 627.

### The Nom rule in rooted classification

A rooted run with counting takes ontologies in which a nominal, an inverse property and an
at-most restriction or a functional property meet. The journal's Nom rule names the
elements that reach a bounded constant by auxiliary constants, numbered by depth so that
every context and schedule names each with one id, and the root seeds the `owl:Thing`
consequences at each auxiliary constant on its first arrival. A Nom inference past the
default depth bound of four, or a lower bound when the constant ID space fills earlier,
passes the counting bound, and the run then starts again without counting. Across the 41 fixtures that the census found refused for this reason, 32 now
take the rooted run, and 17 of them are taken whole with HermiT's taxonomy.

### Object-key encoding per key

Rooted classification chooses the reduction of each object key. Keys keep the pair
encoding while all keys' pair encodings fit the axiom limit, and otherwise move to the
factored encoding in order of the inclusions they save. Sparse keys with 64 and 96 names,
which the pair limit refused, now finish with HermiT's taxonomy. The factored encoding
uses a named enumeration that bounds the key class, for `n + s(m + 1)` inclusions over
`s` subjects, `n` names and `m` properties. A key with several such bounds takes the one
with the fewest subjects. Once admitted, neither the bound nor the encoding depends on
axiom order, and the memory that the bound selection asks for does not either.
`SPARKLES_ROOTED_FACTORED_KEYS=1` forces the factored encoding and
`SPARKLES_ROOTED_FACTORED_KEYS=0` forces the pair encoding. See the
[comparison](docs/benchmarks/el-classification/RESULTS.md#object-key-encoding-per-key).

### Counting by default in OWL 2 DL classification

OWL 2 DL classification counts by default (roadmap item 896). `Limits::default()` sets
`counting`, and the CLI, the server and the bindings take that default. A run with
number restrictions, functional, inverse functional, disjoint or asymmetric object
properties takes them into its case analysis and answers in full when it finishes within
its bound. An attempt that passes the bound classifies again without counting and
reports those axioms as before. `counting: false` or `SPARKLES_COUNTING=0` gives the
classification without counting. The probe of item 768's data attempt now refuses only a
run with an axiom that needs counting, by the test that decides whether Tier D counts, so
ontologies with data properties and no such axiom keep the data attempt. A maximum inside
the filler of a minimum of zero needs no counting, since that minimum is `⊤`, and neither
does a class of a disjointness that the normalization never reads. The
universal-property cases of `SPARKLES_ROOTED_TOP_CASES=1` still split a rooted run that
may count but has no axiom that needs counting. In a four-thread screen on a Boat worker the
default gives the answer of the
classification without counting on 203 of the 206 ORE 2015 DL development files that the
reader takes, and complete taxonomies that agree with Konclude's on ore_ont_6485, ore_ont_6952 and
ore_ont_10140. In one-thread rounds of the 39 files that a four-thread screen of all 207 files or earlier
measurements flagged, ore_ont_6485 takes about four times its time without counting, under
an exception that the maintainer granted for its complete taxonomy, and the other 38 stay
within twice that time. Seventeen of them read 1.01 to 1.66 times in both rounds without a
counting attempt, which item 1608 records. The maintainer waived the Intel confirmation
before the change, and items 1605 and 1606 follow the confirmation on `atlas` and the cost
of ore_ont_6485. Two generated
fixtures with self restrictions beside counting gave a weaker but sound answer until item
1555 resolved item 1607, and
an ontology whose disjunctive rules count no longer keeps its contexts across edits
(item 953). `el_classify` and
`incremental_classify` take `--no-counting`.

### The Horn rules leave unfolded negative existentials out of the table of existentials

A negative existential restriction over a property that chains reach, which the automaton
of the inverse property unfolds into universal restrictions, also stayed in the index's
table of existentials, whose rule repeated what the universals send. Roadmap item 693
leaves it out when the reduced automaton keeps the transition by the property's inverse
into a final state, as F24 argues. Every unfolded restriction of GO, `ore_ont_14817` and
`ore_ont_9663` leaves the table, and on one thread the runs derive 4.1%, 7.7% and 7.1%
fewer conclusions and take 0.39%, 1.14% and 0.70% fewer instructions per classification on
a Boat worker, with the same taxonomies. The worker's paired rounds do not resolve a change
in time. On the benchmark host, an Intel Core i5-13500, five paired rounds are faster in
every round on all three files, with median ratios of 0.995, 0.990 and 0.992. The taxonomies are also equal on the 205 ORE
2015 DL development files that both sides classify and on 3,537 generated Horn
ontologies. `SPARKLES_HORN_UNFOLDED=keep` keeps the entries for a comparison. A count on the same files showed that letting a
conjunction context read its largest member's conclusions would save at most 1.2% of the
conclusions on the Uberon files, or 5.2% if the member sent only the classes that a rule
reads, before the cost of the messages between contexts, and that candidate was not built.

### Kept helper threads for the OWL saturation

A saturation on several threads that does not run in Tier D's steps runs its helpers on
threads that the process keeps between saturations, so a later saturation wakes them
instead of starting new ones. A kept thread ends two seconds after the end of its last
job. On a Boat worker, waking seven helpers takes the first worker 16 to 21 us against 79
to 114 us for starting them. The process keeps separate records of what a wake and a
spawn last took. The first worker waits as long as the last spawn took before it creates
threads. Before it wakes kept threads it waits as long as the last wake took and at least
6 us for each helper, but never longer than the wait before a spawn, and it claims all the
waiting threads it needs at once or none. With records of 17 us for a wake and 90 us for a
spawn, a pool that has ended its threads is not restarted after a wake's short wait, and a
saturation of 25 to 40 us on eight threads wakes none of its seven helpers. Until it
starts the helpers, the first worker looks at the clock after about a quarter of the
remaining wait at the rate of its activations since its last look, and after at most 16
activations, instead of after every activation. Item 819 stays open for the measurement
on `atlas`.

### Realness only where R7 reads it

The Horn rules with individuals send the realness of a link's source only along a role
that an at-most restriction of the index can count, and along every role when a property
chain composes into such a role, since a composed link carries no realness. In the
global saturation the rule of an existential restriction no longer sends `owl:Thing` and
the individuals the realness of a predecessor, since the saturation makes them real when
it initializes them. On `ore_ont_4510` the rules apply 1.76 against 2.04 million
conclusions on one thread with the same taxonomy. Level 4 of `SPARKLES_HORN_RULES` is
the new default, level 3 filters only the realness of a link's source, and level 2 keeps
the earlier notifications for comparison.

### Subsumption buckets and single-premise products in the disjunctive rules

The buckets that the disjunctive rules read to find a clause that subsumes a new one
keep each clause's signature and a hint that it is dead, so the search skips most
entries without reading the clause. Each entry grows from 4 to 16 bytes. A product
whose lists each hold one premise builds its single conclusion in place without the
copies and records of the general steps. On BioTop, ore_ont_12141 of the ORE 2015 DL
sample, the two changes remove 3.1% of the instructions of a one-thread run.

### Data atoms in counting classification

Classification with `Limits::counting` takes supported data restrictions, ranges,
assertions and functional data properties through the datatype checker, beside
functional and inverse functional object properties and number restrictions, in
unrooted and rooted runs. With counting, nine ORE 2015 DL development files that left
axioms out classify completely and match HermiT's taxonomies, among them ore_ont_1445,
ore_ont_3231, ore_ont_7584, ore_ont_7639, ore_ont_13306 and ore_ont_15273, and with
counting and the rooted option so do ore_ont_10321 and ore_ont_9904. These complete runs
take up to about 163 ms on one thread, where the Horn rules took up to 32 ms and left
axioms out. ore_ont_8273 and ore_ont_15993 make counting attempts that pass the counting
bound and give their earlier answers in about 539 ms and 199 ms. Classification without
counting gives the same answers as before.

### Universal restriction lookup on ordinary edges

The disjunctive OWL classifier skips processed clause holders that cannot
propagate a universal along an ordinary successor edge.

### Rooted maximal literal selection

Rooted classification selects maximal literals in linear time for heads of atoms over
the local variable, heads whose atoms include a successor term, and function-free
ground atom heads under the shared ground order. Selection preserves all maximal
literals in head order.

### Data atoms in rooted classification

Opt-in rooted runs without counting classify supported data restrictions and
assertions through the datatype checker. Data and mixed keys with singleton
witnesses compare datatype values and can derive equality between named
individuals. ore_ont_9904 classifies completely and matches HermiT's taxonomy
and consistency verdict.

### Rooted universal existentials with small superclasses

Rooted classification treats the filler of a universal existential as empty when
its superclass is bottom or a nominal smaller than an asserted set of pairwise
different individuals. The generated C4 reduction finishes within the default
rooted bound with HermiT's taxonomy. The opt-in switch
`SPARKLES_ROOTED_WEIGHT_CLAUSE_HEADS=1` orders rooted clauses by length with
extra weight for the head and omits normalized tautological product unions.
With the switch enabled, part022 p01 finishes within the same bound with
HermiT's taxonomy in every selection and marker mode tested.

### Rooted Eq looks up the partners of blocked equalities (item 1521)

With equality blocking on and no self restriction or irreflexive role in the ontology, a
rooted run now finds the partners of `x ≈ u` from the two query forms the blocking admits
instead of scanning the stored clauses, in both premise orders. Outside a query context the scans are skipped,
and in a query context `x ↦ u` reads only the class's unit. A new literal over x skips the
stored equalities over x while no live clause holds `x ≈ f(u)`. An ontology with a self
restriction or an irreflexive role keeps the full scans. Conclusions, work counts and taxonomies are unchanged on the
167 development inputs measured, and the partners Eq examined for `x ≈ u` fell from about
1.65 million to 181,000. User-space instructions fell by up to 5.6% on the `shoi`
fixtures. `SPARKLES_ROOTED_EQ_PRESCAN=0` restores the full scans. Debug builds check each
skipped scan against the admission test. The live count adds 8 bytes to each store's term
index, and its flag on each stored clause fits in existing padding.

### Conditional contradictions under a body literal (item 1525)

A context's store of the disjunctive rules keeps each clause with an empty head and a
nonempty body under one literal of its body. The search for a stored clause that
subsumes a new one reads only the buckets of the new clause's body literals, so a new
clause with an empty body reads none, and the answers are those of the scan of every such
clause. In the ORE 2015 DL development runs that finished, the lists and buckets that the
searches reach are 2.9 to 4.6 times shorter in total, and Boat's timings left the
difference unresolved. Each context's store
takes 32 bytes more. `SPARKLES_DL_ANCHOR_CONTRADICTIONS=0` restores the single list, and
item 1565 follows the backward pass, which still reads every stored clause.

### Counted loops in Tier D

The disjunctive and rooted rules count the current element as its own neighbour when a
self restriction, a reflexive property or an equality gives it a loop on a counted role.
A maximum then merges the element with a successor, its predecessor or a named
individual, and the rooted rules count a named individual and its successor terms the
same way. Such runs keep their self and reflexive axioms instead of falling back.

### Witness terms of each holder beside counted loops

A run without the rooted option that counts a loop and has a minimum of two or more gives
each minimum a holder whose witness terms differ under it, as a rooted run does, in place
of witness classes disjoint everywhere (roadmap items 1555 and 1607). A holder can then be
one of its own witnesses, and the run keeps its self and reflexive axioms. That chosen
holder-conditional encoding disables number-order rewrites. The fixtures sriq-019 and
sriq-033 (item 1607) take every axiom with counting and give HermiT's taxonomy, and 23
more fixtures of item 603 leave fewer axioms out than before. A run that passes its bound
with these witnesses retries without holder-conditional witnesses before dropping
counting. When OWL 2 EL took no self or reflexive axiom, that retry uses globally disjoint
witness classes, leaves self and reflexive axioms outside OWL 2 EL out and reported, and
retries on one thread when `Limits::dl_steps` is false on multiple threads. When OWL 2 EL
already took a self or reflexive axiom, disjunctive normalization declines the
disjoint-witness route and the classifier falls back to the Horn rules while keeping that
EL axiom. In approximate development measurements on a Boat worker, `sriq-010` takes that
retry and gives the earlier answer after about 385 ms instead of about 10 ms, which item
1670 follows.

### Data attempts in Tier D take more constructs and keep their contexts (items 1387 and 1388)

An unrooted Tier D data attempt now takes universal, maximum and exact data restrictions in
negative positions through their duals, `DisjointDataProperties` over checker properties
and datatype definitions outside OWL 2 EL, which declined the attempt before. The valid
clauses of a checker component are enumerated over connected sets of its atoms, so
sixteen or more atoms no longer decline a component by themselves. A component
declines before its first check when it has more heads than the cap of 65,536 or the
square of its element count passes 64 times the cap, and later when its generated sets
and checks pass the cap, a check meets a checker bound or a value space is one the checker
does not count. The graph of links covers only the properties of a component's elements
and those above them, with lists of disjoint partners, so a component of many properties
and few atoms holds tables linear in its properties. The pairs of a data property
disjointness are admitted before they are reserved, against the caller's limit and the
pool's grant with every list that is live while they move, in Tier D and in the Horn
normalization, and
the largest cardinality, 4,294,967,295, is taken on the left. A disjointness of checker
properties or a datatype definition outside OWL 2 EL asks for the attempt when no data
restriction does.
HermiT 1.4.5 gives the answers that the new tests pin for every construct the attempt now
takes. A probe that asks for an attempt ends its pass before the Horn normalization and
the index, and a data restriction over several properties no longer asks for an attempt
that would decline. An attempt keeps its contexts for an edit whose axioms name no data
property, datatype or literal, and after a decline in a component's clauses such an edit
runs the pass without the attempt again, whether it adds or removes axioms, and keeps the
cause of the decline for the next such edit. A kept run
whose probe refuses for what its interner holds starts again from nothing when the
interner may hold an earlier Horn normalization, unless the axioms alone refuse the
attempt.
A run that takes the attempt builds one index where it built two, and the nineteen ORE
2015 DL development files that parse give the same answers as before.
Components past the cap, edits of data axioms and the restarts of kept runs whose EL part
holds what the probe refuses remain open as items 1595, 1596 and 1597.

### Inferred ontology reads and entity reports over MCP and the CLI

`sparkles ontology` adds `entities` and `entity` subcommands for local databases and
remote servers in text and JSON forms, matching `/$/ontology/{ds}/entities` and
`/$/ontology/{ds}/entity`. The CLI read commands `summary`, `axioms`, `entities`,
`entity` and `check` take `--inferences` to include materialized inferences and report
their freshness (on stderr for non-JSON `axioms` output, using the `Sparkles-Inferences`
header that `GET /$/ontology/{ds}/axioms?format=ofn&inferences=true` now emits), while
offline file checks refuse the flag.

MCP adds the read-only tools `ontology_entities` and `ontology_entity` in the `explore`
and `admin` profiles, and `ontology_axioms` (listing mode), `ontology_entities` and
`ontology_entity` take `inferences` with freshness metadata in the response under caller
graph visibility and result byte budgets. Edits through `ontology_axioms` refuse
`inferences`.

### Classification with the assertions by default (item 1279)

A classification reads the assertions the store or the file holds with the terminology by
default, in Rust, over HTTP, in the Python, Node.js, JVM and FFI bindings, and in
`sparkles ontology classify`, so an ontology with individuals answers for the whole
ontology. `assertions: false` and `--no-assertions` classify the terminology alone, as
the default did before, and `--assertions` stays accepted. A default run whose
assertions have no logical content and all map to axioms answers as the run of the
terminology alone, which the dataset keeps and reuses, and its `classificationSource`
reports `producer.assertions` false. A default run over assertions with logical content
is not kept, and roadmap item 590 records keeping it. A default run that writes its
taxonomy refuses any commit between the classification and the write. The read that
decides whether the assertions add nothing decodes them under the request's memory
budget. Every classification counts the triples of a SWRL rule as unmapped, since it
cannot run the rule. A rule's atom lists already mapped to no axiom, and its own SWRL
triples now count too, so a rule without a list, such as a `swrl:Imp` typing alone, no
longer answers complete. That includes the triples of a SWRL predicate that the ontology
declares an annotation property, which the terminology reads as annotation assertions, in
a store, in a file read from triples or from axioms and in the working ontology that the
`classify` step of a chained command reads. Their search keeps a count and a bounded
sample under the memory budget. Roadmap item 1302 records the chained transformations,
which still read those triples as assertions. The OpenAPI document lists `assertions` as a query parameter of the
operation. The Ontology Workbench asks for the terminology alone, since it reads the
kept classification.
On GO, whose assertions have no logical content, the default costs nothing measurable.
On GO with 400,000 individuals, each with one class assertion, the default answers
complete and consistent where the terminology alone answered `unknown`, in a median of
8.92 s cold against 5.86 s on an 8-vCPU Boat worker, and a repeat takes about 3.1 s
instead of 2 ms, with the peak resident memory about 2.5 GB instead of 1.7 GB. These are
approximate single-host numbers. See
[the F24 outcome](docs/specs/F24-owl-classification/SPEC.md#classification-with-the-assertions-by-default).

### Ontology classification, DL queries and Manchester parsing over MCP and CLI (items 586 and 661)

MCP adds `ontology_classify`, `ontology_dl_query` and `ontology_parse` alongside `ontology_axioms`. `ontology_classify` runs OWL 2 EL, Horn and disjunctive classification with class descriptions, bounded class frames, `elOnly`, `partial`, `strict` and `expansion` under caller-scoped graph visibility, import-map resolution and MCP limits, and supports taxonomy writes to a `target` graph with `dryRun`, `changes`, `ifHead` and compact committed-write receipts when updates and write grants allow them. `ontology_dl_query` and `ontology_parse` evaluate DL query expressions in Manchester, functional-style or JSON form and parse Manchester syntax against the ontology's vocabulary, prefixes and import map, returning `invalid-manchester` with UTF-16 spans and bounded candidates (`candidateCount`, `candidatesTruncated`) on parse failure. The CLI adds `sparkles ontology dl-query` and `sparkles ontology parse` against local databases (`--loc`), ontology files (`--file`) and remote servers (`--server` with `--dataset`), reporting unknown satisfiability or consistency statuses and Manchester span diagnostics.

### Git ref import and inbound webhooks (F25 Phase 3, item 460)

Sparkles imports canonical Git trees from a Git ref onto `git/<remote>/<ref>` tracking
branches as net-change commits through `Dataset::import_git_ref` and `sparkles git import`,
without touching the repository's working tree or index. A tracking branch starts at its
target's empty genesis commit, so a first import adds data to a populated target and
deletes none. A cloned dataset, whose first commit holds its data, refuses to start one,
and so does a restored dataset whose first commit history can no longer reconstruct. Imports merge into a target branch with F09 under the `none`, `fast-forward` or
`merge` policy, and repeated fast-forward syncs succeed while the target has no change of
its own. That check runs in the F09 merge through the new
`MergeOptions::require_unchanged_target` by stored quad identity, so a target that replaced
a blank node with an isomorphic copy is refused. F09 computes it against the heads it read
before it takes the target's writer, and publishes only when the target's head has not
moved by then. The check also applies when the tracking branch has not moved, so a repeat
sync of an unchanged ref is up to date only while the target still holds the merge base's
quads, and every sync pays for it. A target with several merge bases is refused before F09
builds a virtual base. The check compares the commits' quad counts before it reads any
change, and otherwise holds both branches' changes as stored keys without decoding quads.
Where the change log supplies history that the write-ahead log no longer holds, it keeps
one entry per logged change, so its memory follows that history's churn. Branch names under `git/` are reserved for the importer and make `branches.json`
format 5.

The server configures remotes in a versioned `git-sync.json` through
`/$/git-sync/{ds}/config` and reads repositories only under `serve --git-sync-root`. The
webhook route verifies GitHub and Standard Webhooks HMAC-SHA256 signatures and deduplicates
deliveries by their signed content. The manual sync route needs unrestricted write and
F09's merge grants, and configuring remotes needs admin on every branch and graph. Runs
execute as `git-import` durable jobs, which only the server submits and claims and no
schedule stages, through a dispatcher that also resumes work after a restart. Git
commands run in their own process groups under a deadline that bounds the import, and on
Unix their output is read without blocking and closed at return, so a helper that leaves
the group cannot keep a reader alive. A fetch from a configured remote resolves the remote's effective URL, including
`url.<base>.insteadOf` rewrites, and its transport settings from one configuration snapshot,
pins them through Git's `GIT_CONFIG_COUNT` environment rather than the `git fetch` command
line so later configuration changes cannot redirect the fetch and Sparkles omits the primary
URL, proxy settings and secondary URLs from its `git fetch` process arguments, and a failed
fetch withholds git's standard error. The worker renews its lease from a second
thread while git commands run (starting with the initial repository probes) and the tree
is read, and a failed renewal stops the running command. It checks the live attempt without
writing right before each dataset change publishes, including each prefix operation.

### Deferred marker notices in rooted classification

The marker repair defers notices of processed root units until a ground return body
needs them. With shared facts and merging, the borrowed-input run of ore_ont_14924
finishes after 325,143 conclusions and gives HermiT's taxonomy. The cautious merge-only
run of shoi-022 and the 300-different-individuals fixture finish within the rooted bound
with repair enabled. Item 1425 tracks the returned products that still take the eager
merge-only run of shoi-022 past the bound.

### Rooted OWL cardinality counting

A rooted run with counting enabled includes role atoms from the local element
to named individuals and their successor terms when applying object maximum
cardinalities. A qualified edge keeps the conditions and alternatives of its
role and filler premises, so a query-dependent merge stays conditional.

### Serial WAL commit measurements

The unified commit path meets the native writes benchmark's 10% p50 and p90 limit
in all eleven serial cases on `forge`. In the comparison of `3ba8f6d6` and `a599af6a`,
annotated inserts took 24.3% to 25.4% less time at p50. Item 1490 follows the measured
costs for commits without messages. See the
[writes results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/writes/RESULTS.md#serial-latency-of-the-unified-wal-path).

### The Horn rules with individuals against Konclude (item 885)

On `atlas`, the classifier at a599af6a classified the 47 Horn files with individuals,
functional data properties or top properties of the ORE 2015 DL development set faster
than Konclude 0.7.0-1138 on every file in every round, on one and four threads. The
geometric mean of the classification ratios is 0.087 on one thread and 0.084 on four, and
Sparkles' read plus first classification takes 0.18 and 0.15 of Konclude's process wall time. Every taxonomy equals HermiT's on
the 44 files with a HermiT reference and Konclude's on the other three. `ore_ont_8737` and
`ore_ont_16744`, which took 34 and 43 s on four threads when item 692 landed, take 1.5 and
1.8 s. No file needed a follow-up item.

### Rooted classification work bounds

Object keys bounded by an enumeration of named individuals generate rules only
for pairs of those subjects. Value restrictions on the universal object property
simplify to `owl:Thing`, and the root omits promotions subsumed by live root clauses.
s2-g2-011 and the premerged shoi-022 fixture finish within 524,288 conclusions on
one and four eager threads with HermiT's taxonomies.

### Self restrictions in disjunctive classification

Disjunctive and rooted classification now take `ObjectHasSelf` and reflexive
properties. The classifier canonicalizes loops across inverses and equality,
including loops formed when a rooted equality joins the endpoints of an
asserted property. Runs that need to count a loop still fall back and report
excluded axioms. `ore_ont_12107` gives HermiT's taxonomy with no excluded axioms
with counting and a raised work limit.

### Factored object keys in rooted classification

Set `SPARKLES_ROOTED_FACTORED_KEYS=1` to try a rooted object-key reduction that
generates one family of class axioms per named subject. A two-property key over
64 names generates 256 inclusions. Pair enumeration remains the default because
factoring can increase saturation work and cause a rooted run to fall back.

### A rooted run ends its work sooner after a stop (item 1260)

An activation of a rooted run now ends at the first conclusion after a stop of the run.
Before, it applied and stored up to 4,096 more conclusions before its next check of the
bounds. The root's flush ends when a stop interrupts the rules on a clause, before it offers
that clause to the registered contexts. It also ends when the root derives the empty
clause, and the root derives nothing more until its activation applies that clause. Before,
the flush offered the clause and went on to the next ones. The empty clause also ends the
inference that derived it, so its later conclusions and products admit no scratch and
cannot stop the run before the activation applies it. The marker pass that `Limits::rooted_decline` and
`SPARKLES_ROOTED_MARKER_DIAG` run after a rooted run saturates now checks the deadline and
cancellation as it copies the contexts and counts the pairs, reading each list entry by
entry so that no more than 1,024 entries pass between two checks, and a stop ends the run with
`Error::Cancelled` or `Error::Timeout`, as the later stages of a run with `Limits::partial`
already did for a stop after its saturation finished. The last step of a wide product has checked the bounds
between its unions since item 1291, and a new test covers it. Rooted runs never run in
steps, so the root's give-way after an offer in a stepped run, which matches the flush of
another context, is not reached by any driver. Item 1510 follows the activations of runs
that have neither a root nor named-domain rules, which still check for a stop after every
4,096 conclusions. Answers of runs that finish are unchanged, and rooted runs stay off
by default.

### Fewer repeated counting products (item 1232)

When a new unit of a restriction replays the clauses of a successor that already had an
edge, it now leaves out each clause with no need that the unit satisfies, since Pred
already made those products with the same premises. A ground product of Hyper or of the
at-most rule at a constant holds its first 4,096 fresh choices and derives only those
that contain no other choice. A context that promotes conclusions to the root derives
every choice as the product makes it. The held choices and their comparison are charged
to the memory budget before they are built and given back once they are done. The replay
filter and the comparison's signatures and pairs check the run's bounds at least every
1,024 reads, even inside one wide clause or choice. `SPARKLES_COUNTING_LATE_EDGED=0` and
`SPARKLES_ROOTED_GROUND_PRUNE=0` restore the earlier behaviour, and exactly
`SPARKLES_COUNTING_LATE_EDGED=2` selects the unsound control that replays none of those
clauses.

f1-chain c2766 and c3138 finish within the rooted bound on one and four threads with
cautious expansion, and the generated qualified at-most set gains 4 complete answers.
No configuration of the generated sets or the gate corpora lost an answer, no complete
answer that HermiT checked disagreed with it, and their DL work fell by 0.33% to 0.46% on
the rooted routes.
Roadmap items 1465, 1466, 1467 and 1576 follow the remaining at-most cost, a fixture for
the kept replay, pruning in contexts that promote to the root and the unbounded cost of
comparing waiting choices, which a constructed product raises from 1.74 ms to 844 ms.

### Licence gates on export and publication

Graph Store downloads, dumps, repository backup creation, Git exports and
linked-data documents warn when the catalog cannot clear the exported data for
redistribution. `--license-policy enforce` refuses these exports. Warned HTTP
responses carry `Sparkles-License-Warning`, and offline commands print one warning
to standard error. The administrator's NOTICE records the attribution and licence
obligations.

### Durable and automatic classification (item 589)

A classification can run as a durable job of the built-in `classify` kind, which the
server's own worker claims and runs without a request deadline. The run renews its lease,
stops when it is cancelled or the server drains, and is classified again after its retry
when a drain or a restart interrupts it. Its publication replaces the definition's graph with the taxonomy and its
PROV-O provenance, and its checkpoint records the classified commit. A run of the whole
dataset becomes the dataset's kept classification of that commit. `GET`, `PUT` and
`DELETE /$/ontology/{ds}/auto` configure automatic classification after commits, with a
debounce and a maximum delay as `/$/reason/{ds}/auto` has. Commits that arrive while a run
waits are classified together, and the taxonomy's own commit is not classified again.
A submitter must read every graph and write the taxonomy's graph under a view that
protects no triple, the publication replaces that graph under the writer, and a refused
automatic submission is tried again after a growing delay.

#### Format

`jobs.json` stays at format 1 and may define the `classify` kind, which earlier releases
refuse. The automatic classification is kept in `ontology-classify.json`, format 1.

### Atlas timing of the streamed response hand-off (item 534)

A pool-routed cursor opens and serializes in one blocking task, and an eligible
`execution=auto` cursor drains in place before it hands off to a streaming producer. On
`atlas` at 1.05M triples with 12 threads, dcdf4726 against 5369883f saved 61 to 89 µs of
streamed wall time on the nine queries under 1 ms, and a streamed answer took 0.08 to
0.20 ms more than an eager one on them, against 0.17 to 0.29 ms before. Every cell of the
run failed the same-binary spread diagnostic, so item 534 stays open for a valid
comparison of fbe62c12 against 5369883f. Item 1680 investigates the slower observations in
the other modes across the range, and the
[synthetic results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#streamed-response-hand-off-on-atlas)
give every ratio.

### Verified source loads and vocabulary policies

Source recipes verify pinned distribution checksums and replace the listed graphs in
one commit. The source manager supports load manifests and reloads, deterministic
import locks, public metadata harvest previews, vocabulary graph bundles and IRI
reservations. The HTTP API, `sparkles source` and the MCP catalog tools expose the
operations. The Sources page registers URLs, builds recipes and shows provenance.

#### Format

`resources.json` uses format 3 when a vocabulary sets `iriPolicy`. Recipes, load
plans, import locks and commit-bound load manifests start at format 1. Persistent
backups include source manifests through the captured commit.

### Rooted runs leave out equality rewrites into held units (item 1406)

A rooted run without counting now leaves out an Eq rewriting whose rewritten literal a
context already holds as a live unit of its store. A context that sends its ground facts
to the root uses only units that the root delivered. The unit subsumes every conclusion of
such a rewriting, so a completed saturation stores the same clauses in every context and
the bound counts fewer conclusions, which lets some bounded runs finish. s1-g1-112 of item 805's generated ontologies finishes within
the rooted bound with HermiT's taxonomy after 300,911 conclusions, where it needed
531,154 and passed the bound. On the generated ontologies that finish on one thread, with
and without shared facts and merging, the live clauses of every context are the same
with the rule on and off.
`SPARKLES_ROOTED_EQ_UNITS=0` turns the rule off, and rooted runs stay off by default.
Item 1435 follows the repeated conclusions that remain.

### The rooted bound scales with the named classes (item 1061)

The bound of a rooted run without counting is now 32 derived conclusions for each visible
named class when that is more than 524,288, which is the case above 16,384 classes.
ore_ont_15803, with 398,583 named classes, needs about 3.8 million conclusions and now
finishes with HermiT's taxonomy on one and four threads, where it passed the fixed bound
and gave its default answer. `SPARKLES_ROOTED_BOUND_PER_CLASS=0` keeps the fixed bound. An
explicit `Limits::dl_work`, the adaptive bound of the stepped schedule and the counting
bound keep their precedence, and rooted runs stay off by default. Item 1061 closes with
shoi-022 finishing within the bound under shared facts and merging. Items 1405 and 1406
follow the 33 generated ontologies that still pass the bound, and item 1337 follows
ore_ont_14924, which now passes it because of the marker repair's charges.

### Local universals under the rooted marker repair

When a live ground marker supplies a local universal premise, the rooted run defers
the alternative singleton premise with one ground condition. The nested-condition
family finishes within the default rooted bound and matches HermiT's taxonomy with
the marker repair enabled. Items 1515 and 1516 track disjunctive discharge and root
returns that still need a completeness argument.

### Universal-property cases in rooted classification

Small rooted runs can replace the universal-property hub with cases over class
nonemptiness under `SPARKLES_ROOTED_TOP_CASES=1`. The probe, cases, constant merges
and named equality splits share the original work bound. Completed consistent leaves
contribute closed classification and instance answers over the input signature.
All 36 generated ontologies in the work-bound cohort match HermiT within
524,288 conclusions on one thread and four eager threads.

### Faster failed counting attempts in OWL classification

A classification with counting requested, whose counting run passes its bound, now costs
little more than the classification without counting. Unless the run is rooted, the run
that starts again without counting takes the attempt policy of a run without counting, with the bound of
`Limits::dl_attempt_work`, the limit on the width of a product on one thread and the
driver without steps, where it had a bound of 4 million conclusions of its own. A run that
counts also charges the candidate entries that its Pred rule reads to its bound, one
conclusion for every 16, and checks its bounds during those scans, so that an attempt that
reads millions of restrictions without deriving anything gives up. On one thread on a
Boat worker, ore_ont_541 of the ORE 2015 DL sample with counting requested takes 1.08 times its run
without counting, where it took 3.39 to 3.51 times, and ore_ont_14817 takes 1.23 to 1.49
times, where it took 3.35 to 3.74 times. A quiet Intel host has not yet confirmed these
figures. The 206 development files that give a
taxonomy give the same taxonomies with counting as before. On four threads the run after
a failed attempt no longer ends at 4 million conclusions, so ore_ont_14817 and
ore_ont_9663 with counting requested cost about what their runs without counting cost.
`Stats::dl_work` counts the charged entries with the conclusions. Counting stays off by
default.

### Combined SHACL and ShEx write-time validation

A dataset can enforce both languages with independent modes, data graphs and baseline
policies. Writes and merges evaluate both guards on the same candidate state and return
one report section per guard. ShEx can combine a checked file copy with ShExR from named
graphs. Both `shex validate` and `validation` accept the local outbound policy flags
for schema imports.

### Dataset storage quota accounting

Dataset quotas now exclude unused write-ahead log, delta vocabulary and change-log
segment space independently for each branch. Change records and sealed segment indexes
count toward the shared quota.

### Rooted counting rule dispatch (item 1535)

Rooted counting looks up qualifier and maximum rules by role and holder when a table
has at least 128 rows. Skipped rows are still charged to the work bound, so work counts
and the reads where a work bound stops a run match the scan. Rooted runs whose counting
tables are all shorter build no lookup tables and keep the scan. On padded generated
inputs with 129 and 257 rows the lookup took 0.81 to 1.02 of the scan's time, below 1
in 11 of 12 rounds, in approximate development timings.

### Ordinary counting rule dispatch

Role premises in ordinary counting look up maximum, lazy cardinality and
qualification rules by the role each rule requires. Matching premises retain
their original order. The classifier charges the lookup tables to its memory
budget and uses the scan when it cannot admit them.

### Counting with the order between number restrictions

A run that counts without the root, with `Limits::number_order`, blocks a minimum by a
stronger minimum that holds under the same clause, applies the inclusions between
minimums that the order generates to units only, names each negative existential
restriction over a simple role, and normalizes an exact or minimum cardinality on the
left of an axiom with the axiom's other conjuncts as its guard. With these,
ore_ont_6485 of the ORE 2015 DL sample classifies with counting and gives Konclude
0.7.0's taxonomy, as the two versions of the Protein Ontology already did with the order. F24 records the argument for each change
and the second idea of item 896, a positive existential restriction left unexpanded
where its negative name holds, which is not built. Counting stays off by default, since
ore_ont_541 and ore_ont_14817 cost 3.4 to 3.5 times their runs without counting with
counting requested, in approximate measurements on a Boat worker. Roadmap items 1395 and 1396 follow them.
### Lemmas of the rooted selection and ground-body cut

Item 1220 records single-edge Pred transport, Join with exact producers in any holder,
and ordinary-edge simulations of the query core's forward Eq rewrite and of Factor.
Rule tests witness these steps, the blocked second Pred hop for a conditional head over
a constant's successor, loss of maximality after Join, and the two repaired partner
lookups with the repair on and off. The proof still needs producer availability or
replacement reducts across successors and the remaining query Eq and Factor cases.

Item 1220's proof work closes the fourth and fifth obligations of item 1250's ground-body
cut and the finite part of the sixth, and an independent audit checked each argument against
the code. No body of a context other than the root holds a literal over a successor term of
a constant, so a ground body literal is always over constants and Join takes it as its pivot.
The flags of the selection and the cut follow the bodies of the clauses that reach the rules,
so no clause with an empty body is cut. The fifth obligation is vacuous under the hypotheses
of the stage of facts, since a live subsumer of a producer has a literally empty body. The
filter of the return passes the two uses of the return that the argument makes, relative to
the availability of the producers and a completed saturation. The discharge in
the query context is stated for literals that a clause with an empty body produces in that
exact form, and not for every literal that holds in the model. Unit tests check the bodies
and the flags after every finished saturation of the `shoi`, nominal, key and top-property
fixtures and eleven new ones, in the default arm, the cut with the selection off and the
uncut control, with expected flags computed independently of the rules. The census of the
query case reads every maximal literal of a clause. A setting of the
three switches and the Join exemption for a test's thread lets one test binary run every arm.
The first three obligations, counting, the completeness of the repaired selection and the Eq
and Factor query case stay open. A set of 1,500 generated ontologies built around them gives
8,889 complete answers in 9,000 runs and none that differs from HermiT 1.4.5. The selection
without its repair, which is known to lose, also agrees there, so the set is regression
coverage only. The rules are unchanged.
### Inferred ontology views use the displayed reasoning source

Browse and Workbench named-class frames read their initial clauses from the kept
entity report. A separate disclosure pages through the taxonomy axioms that mention
the selected IRI using the same result and commit. When the kept result is missing
or stale, Browse and Workbench offer an explicit classification or a read of a
fresh materialization at the frame's scope. Property and individual trees and frames report kept
classification availability and read matching fresh RDFS or OWL RL materializations.
Kept property and individual entailments and explanation links remain in items 1380
and 1381.

### Cancellation and deadlines in datatype search

The OWL datatype solver checks for cancellation and deadline expiry during each search
node's feasibility and count-bound scans, with at most 1,024 visits between checks.
An interrupted solve reports a stopped classification.

### Data restrictions in Tier D (item 768)

An unrooted classification without counting whose disjunctive rules were closed only by
its data properties, or whose disjunctive rules left axioms out for their data
restrictions, now starts again with every data component on the datatype checker. Tier D
then takes the data restrictions, domains, ranges and functional data properties as
checker atoms, with the valid clauses that relate each component's atoms. The pass
declines as a whole, and the run answers as it did before, when anything would be left
out, when the clause enumeration of a component passes its cap of 65,536 sets and checks
or a checker bound, or when the Horn rules would take an axiom that Tier D leaves out. On
the ORE 2015 DL development files that the item selected, ore_ont_11401 and ore_ont_7525
now leave no axiom out where they left 15 and 12 out. On a Boat worker an uncommitted
development build of the attempt, before its final preparation and publication of the
clauses, took about 0.9 and 1.0 ms before and about 4.1 and 3.2 ms after, which were the
times of the same files without their data axioms. Item 768's acceptance measures the
current path. The ten other files keep their tier and their axioms left out.
A data attempt keeps no contexts, so the next edit of such an ontology classifies from
nothing, and after a declined attempt only an edit that removes no axiom and adds axioms
inside OWL 2 EL and neutral to the tier keeps the contexts of the pass without it. `Limits::tierd_data`, which `SPARKLES_TIERD_DATA=0` turns off, keeps runs on the
previous path. The rooted run's data and runs that count remain open as items 1385 and
1386.

### SERVICE enhancer cache slices, disk tier, management functions and parallel requests

The cache of remote SERVICE results keys an entry without the outermost LIMIT and OFFSET
of its request, so a request whose solutions all lie among an entry's rows is answered
without a request. A short response is not taken as the end of the result, since an
endpoint may cap its responses. Entries expire after `--service-cache-ttl` seconds
(3,600), which changes the earlier behaviour of keeping them until eviction. The server
keeps entries per credential with its OIDC scopes, endpoint, dataset branch and graph
view, where it used to key them by principal and endpoint. A persistent dataset whose
`service-cache.json` sets `disk` keeps its entries in `service-cache/` across restarts,
under a cap and least recently used eviction, in files of the new kind `service-cache`
(version 1) that hold neither the caller's scope nor credentials. A read-only server
leaves the directory alone. Jena's `se:cacheLs` lists a caller's own entries, and
`se:cacheRm` removes them for callers with `admin` on the dataset through the request's
endpoint when the server runs with `--service-cache-mgmt`. `parallel+n` keeps up to `n`
requests of a loop in flight, capped by `--service-parallel-max` (4), with the answer of
one request at a time. The requests of a wave share the outbound time that is left, and
admit their solutions as they arrive. A failure once the outbound time is spent now
fails a remote loop under SILENT too, and the eager remote loop charges its answers until
it joins them. This completes roadmap item 38.

A response cut short by the request's own LIMIT is kept only when it ends at that limit,
so an endpoint that sends more rows than it was asked for leaves no entry. Under graph
guards the entries of a view are kept apart from those of every other view. A removal
reaches the disk before the memory tier, a lookup between the two cannot bring the entry
back, and a removal that the disk could not sync fails the query. SERVICE caching now
applies in the WHERE clause of an UPDATE, which shares the store's cache, and
`se:cacheRm` works there with the same right. A query that calls `se:cacheRm` inside
EXISTS is refused at planning unless management is enabled, and neither function's
results nor a LATERAL that calls them are kept in the query result cache. Listings show
only http and https endpoints, without user information, query string and fragment, and
every other endpoint as `urn:x-sparkles:unlisted-endpoint`. A wave of parallel requests
that runs out of outbound time fails under SILENT as one request does, and the shares of
a request's time keep one ledger. Entries read back from disk are admitted against the
query's memory before they are decoded. The Fuseki converter reports a dataset that turns
`enableMgmt` off under a server that turns it on, since Sparkles would allow it.

- **Rust compatibility.** `QueryOptions`, `StoreOptions` and `OutboundPolicy` have new
  public fields, so a literal that names every field needs them. `ServiceCache::get`
  takes the request's `Slice`, and `ServiceCache::put` takes the key's `Parts` and the
  `Slice` of the response. `ServiceCache::remove_in_scope` returns `Result<u64>`, and
  `ServiceCache::clear`, `DiskTier::remove` and `DiskTier::clear` return
  `std::io::Result<()>`. `DiskTier::remove_in_scope` is no longer public, and
  `DiskTier::resize` and `DiskTier::retire` are new. `svccache` exports `CACHE_LS`,
  `CACHE_RM` and `UNLISTED_ENDPOINT`, and `StoreOptions::service_cache_files` is a new
  public field.

### Entity and axiom reads from the kept classification (item 588)

`GET /$/ontology/{ds}/entity` and `GET /$/ontology/{ds}/axioms`, the library's wire `entity`
and `axioms` operations, and the new `Ontologies::kept_entity` and `Ontologies::kept_axioms`
take `classification=kept`. The entity report gains a
`classification` member with the kept read's status, result and outcome and the first
pages of the class's direct parents, children and equivalents. The axiom listing pages
the `SubClassOf` and `EquivalentClasses` axioms that the kept taxonomy infers, in the order
of a classification's `format=ofn`, walking the retained taxonomy and charging each page's
rows to the memory budget and the server's query memory pool, which admits the HTTP
listing. A miss classifies nothing and answers null pages, and every answer to a `GET`
that names the selector is `Cache-Control: no-store`, including the refusals of
branch selection, authentication, the rate limiter and the pool that come before the
route. A stop or a
deadline ends a listing while it scans, renders or serializes the page.

`Ontologies::at_snapshot` and `FfiReadTxn::ontology_call` answer reads at a snapshot that a
read transaction or a historical view holds. They refuse a snapshot of another dataset or
branch or of a separately opened copy of the dataset. The methods that take a state accept
only the pinned snapshot, and the request's `at` only at its commit. An unpinned handle's
`open_at` and `head_at` also refuse a state of another dataset, branch or copy before they
read a cache, and `kept_entity_at_opened` and `dl_query_opened` refuse an ontology opened
from one. A pinned
classification or DL query of an older commit never replaces the head's kept result,
including a head that was classified while the pinned run waited for the flight. On the JVM, `keptClassification`, the new
`keptAxioms` and `keptEntity`, the frame projection and the materialized hierarchy,
individual and term reads now answer a dataset returned by `at()` and an active read
transaction at their own commit, where they threw `JenaTransactionException` before. They
still throw it in a write transaction, before anything is flushed. Python and Node.js
selectors are roadmap item 1339.
### Ontology documentation and catalog term search

Sparkles generates ontology and term documentation from readable dataset and catalog
graphs, with definitions, hierarchy, usage, examples and a standalone HTML export.
Catalog search adds lexical and character trigram vector ranking, ontology facets and
autocomplete. An OLS4 REST subset serves search, ontology metadata and asserted hierarchy
under the caller's query grants. This completes roadmap item 461.

### Incremental EL index (item 1365)

A kept OWL 2 EL run whose edit holds only class axioms now patches its index in place
instead of building the whole index again. The index of a run that keeps its normalized
axioms counts how often each expression occurs negatively and positively, and an edit
moves those counts. An expression that starts or stops occurring gains or loses the rules
that a build gives it, the told subsumers follow the inclusions that appear or vanish,
and the disjointness table is grouped again when a set changes. An edit that adds a role
or that the counts do not cover builds the index as before. On the 52,668-axiom synthetic
EL ontology on a Boat worker, the kept index stage fell from 6.6 to 5.4 ms with one
thread and from 5.8 to 3.7 ms with four, the kept edit fell from 18.1 to 16.6 ms with one
thread and from 12.9 to 10.8 ms with four, and every run matched a fresh classifier. These
are approximate Boat timings. The
counts add 8 bytes for each interned expression, and with the room that the index's lists
keep for later patches they add 258 KB or 0.60% of the kept memory on that ontology. The patch
admits each list and array it allocates on the run's memory budget before allocating it,
and it polls for cancellation and the deadline by the entries it reads, so a head with a
long list stops in time. A kept run over a base with individuals, keys or data, which
compared the last index with the new one, now patches the index for an edit of class
axioms and invalidates its contexts by the expressions that the patch changed.

Edits of assertions about named individuals now patch the kept normalized axioms and the
index as well. These are class and property assertions, equal and different individuals,
negative property assertions and class axioms with nominals. The kept state counts how
often the held axioms name each individual, which takes 4 bytes for each individual where
a flag took 1, and the index patch gives the individuals that an edit leaves unmet to the
invalidation. A run over an ontology whose class assertions of anonymous individuals stand
for one another, which reads a list without the redundant ones, now keeps and patches its
state for these edits. On the synthetic EL ontology with 5,000 individuals and 8,000
assertions added, on a Boat worker, a kept run after an assertion edit fell from 50.5 to
22.5 ms with one thread and from 56.5 to 20.3 ms with four, its index stage fell from 33.2
to 13.9 ms, and every run matched a fresh classifier. These are approximate Boat timings.
Assertions over a role with a range, edits that name an individual beside negative self
restrictions when the first individual comes or the last one goes, and edits that name keys,
data, datatypes or anonymous individuals still build the whole index and compare it with the
last one, which the rest of item 1365 follows.

### Incremental EL normalization (item 1254)

A classifier that keeps the contexts of an OWL 2 EL run now normalizes only the axioms
that an edit adds and removes when the edit holds only class axioms and declarations. It
keeps the normalized axioms of the last run, with a count of the axioms that give each
inclusion and a count of the axioms that name each class, so that a class whose last
axiom goes leaves the signature as it does in a run over every axiom. The first edit after
a run without kept axioms normalizes every axiom and keeps them at the end of the run when
the memory budget and the pool's grant cover them, and later edits patch them. An edit that
names an individual, a key, a data property or a datatype, that changes a role or that is
outside OWL 2 EL normalizes every axiom as before. So does an edit of more than an eighth
of the axioms and more than 64 of them, a run over a list that holds an axiom twice or
that leaves out interchangeable class assertions, and a run over a list that defines one
datatype twice with different ranges. A caller other than a `Classifier`, such as the
server's ontology handle, has its list checked for a repeated axiom before each patch. A
kept run whose memory cap covers the run without the kept axioms but not with them starts
again as a fresh run, also when partial answers are allowed. The patch admits the
normalized edit, what it allocates and the growth of the kept axioms before it allocates
them, and it admits what each axiom of the edit adds before it normalizes that axiom. The whole index is still built after each edit, which item 1365 follows.

On a 52,668-axiom synthetic EL ontology with 20,000 classes on a Boat worker, a kept edit
fell from 25.4 to 17.5 ms with one thread and from 18.6 to 12.4 ms with four, and the
kept index stage fell from 15.6 to 6.4 ms with one thread. Every run matched a fresh
classifier. These are approximate Boat timings. The kept state adds about 20 bytes per
axiom, 1.08 MB or 2.6% of the kept memory on that ontology, which `Stats::memory`
reports. The first edit after a run without kept axioms pays a pass over every axiom to
count the classes they name, which took it from 33.1 to 42.6 ms, and the second edit
recovers that cost.

### Required gate suites on protected branches

A protected branch can require gate suites, each pinned at its revision with
`PUT /$/gate/{ds}/{branch}`, and every merge into it runs them on
the merge candidate under the writer lock. A failing suite answers `422 gate-failed` with
each failed check, and nothing is written, unless an administrator's `gateOverride`,
bound to both expected heads, names every blocking check. Each gated merge writes its run
record into `urn:x-sparkles:checks:runs` in the merge commit, merges never carry that
graph between branches, and `GET /$/gate/{ds}/{branch}/runs` marks a record stale when the
suite or a shapes graph it read has changed. A replay into a gated branch answers
`409 cannot-replay`, and a branch that requires suites keeps its protection. The gate
always has a deadline, 5 minutes for a merge task and 60 seconds for each check by
default, and cancelling a merge task stops the running check. A check that timed out
cannot be overridden. Accepted overrides are audited as `gate_override` on both the
request and the task path, and refused ones as `gate_override_refused`. This completes
roadmap item 1136.

The requirement also pins the digest of each shapes graph a suite reads, and a merge
whose starting state holds other shapes is refused with `suite-input-changed` until the
suite is required again. Requiring suites waits for the branch's writer lock, so it never
interleaves with a merge's publication, and a running replay stops once suites are
required. An override names both branch identities (`expect.sourceId` and
`expect.targetId`) as well as their heads, which the refusal's `gate.source` and
`gate.target` give. The gate's checks run under finite memory, row, result and report
budgets lowered by the server's query limits and memory pool. A dry run returns the
verdict under `merge.gate`. `GET /$/gate/{ds}/{branch}/runs` is paged with `limit` and
`after` and reports a run stale when its pinned stored query is gone. Merge tasks are
visible only to readers of both branches, request merges stop when the client
disconnects, and replays never carry the runs graph.

A merge task names the incarnations of both branches and is bound to them, so a branch
listed again under a name neither sees the task nor receives its merge. A cherry-pick
checks a pinned source identity, and the HTTP pick routes refuse `expect.sourceId`. Each
check's result is charged against the gate's 64 MiB report budget as it is retained, a
message keeps at most 4 KiB, and once the budget is spent the later suites are not read.
A history page selects a bounded set of records, decodes at most 16 MiB past its first
merge and passes over a merge past 80 MiB. Setting required suites refuses when the
branch was replaced meanwhile. A graph-restricted MCP merge into a gated branch is also
refused under the target's writer. The gate and the history read stored queries from
the dataset's open catalog. `gate_requirement` is written by the worker that saves the
suites.

The gate also charges each suite the whole run record it writes, and an unjudged suite
its report, so a record it admits always fits a history page, and a cut message keeps no
larger allocation. A history page decodes only the properties a record uses, charges a
literal's datatype and language, and the staleness pass remembers at most 16 MiB of
suites. Stored-query lookups, the heads a merge reads and the gate status all observe the
caller's deadline and cancel, and the head read writes a pending commit group only when
the commit's own writer failed before writing it. A gate budget too small for the
compact verdicts refuses with `budget-exceeded`, a gate budget above 64 MiB is lowered to
it, and a gate past its deadline at its last record refuses. A history page bounds the
subjects it decodes, and a stale revision is answered before any stored-query lookup. A
local merge into a named branch reads the dataset's stored queries, as a server does,
and opening a dataset that owns its store reads its stored-query catalog once. The local CLI merge opens the stored-query catalog before it takes the writer.
An MCP dry run binds its merge fields to the source the verdict judged. An override's
principal is at most 4096 bytes.

- **Format.** `branches.json` is stamped format 4 while a branch requires gate suites.
  Older builds refuse such a dataset.
- **Rust compatibility.** `MergeOptions` has a new public field `gate_override`, and
  `MergeReport` has `gate`. `Error` has the variants `GateFailed` and `GateMissing`.
  `sparkles::write_guard::install` also installs the merge gate. `GateControls` has
  new public fields `cancel` and `pool`. `MergeOptions` also has `expect_source_id` and
  `gate_limits`, `GateOptions` has `limits`, `GateVerdict` has `source` and `target`,
  `RequiredSuite` has `inputs`, and `Preview` has `gate`. `MergeOptions` has
  `whole_access_required`, `GateBudgets` has `gate_report_bytes`, and
  `DatasetState::queries` is an `Arc<stored::Catalog>`. `sparkles::gate::merge::install`
  keeps a gate that is already installed. `SuiteGate::new` opens the stored-query
  catalog of its root when it is made and sees the stored queries of that moment, while
  a `Dataset` installs its gate with its open catalog. `stored::Catalog` has `get_until`, and
  `Staleness` has `with_memo_bytes` and `memo_bytes`. `SuiteGate` has `budgets`, and
  `with_budgets` lowers a report budget above `MAX_GATE_REPORT_BYTES`.

### View access by grant containment

A caller reads an incremental view when its grants cover every quad of the dataset, when
they contain the grants of the view's principal, or when a grant names the view. The
containment test compares graphs, IRI patterns, guards and protections from the grant
sets alone and refuses whatever it cannot prove. A grant names a view in its `endpoints`
as `view:{name}`, which declassifies it for the grantee without opening an endpoint or
adding a graph. Decisions are cached per caller and view, and refusals, declassified
reads and uncached decisions are written to the `sparkles::audit` log as `view_access`
records without graph names. A protection pattern that may answer differently on one
snapshot, such as one that calls `NOW()`, and a caller whose guard is decided per request
under a pattern protection are refused containment. The refusal comes before a read
reports the view's state, waits for it or reserves memory, and a view that is not
attached is decided as one that reads every quad. Listings decide on the same
definition they report, and refused view management is audited with the operation
`manage`. Rust callers ask `Views::authorize` before reading or watching a view for
someone else, and `Views::get_readable` and `Views::list_readable` pair a view's state
with the decision. This completes roadmap item 222.

- **Rust compatibility.** `GraphAccess` has a new public field `views` of type
  `ViewGrants`. Struct literals add `views: Default::default()`, and the constructors
  set it to no views. `Host` has a new method `view_access` with a default that writes
  the audit record. `access::Gap` has the variant `Evaluation`, and
  `GraphAccess::guards_closed` closes the guards of protection lifts as well.

### Stored updates, multi-value parameters and private stored queries (item 39)

Stored queries gain three features that extend the C16 catalog. A definition with
`kind: "update"` stores one SPARQL Update request whose parameters bind through initial
bindings. A run goes through the full write path with the guard, dry-run preview, branch
selection, the commit message and author, and the receipt. MCP offers stored updates as
tools with the same preview-first flow as `sparql_update`. A parameter with `list: true`
accepts repeated query-string values or JSON arrays, with `minItems` and `maxItems`
bounds. The vendored SPARQL parser places its values as a `VALUES` block at the start of
the outermost WHERE group, where an explicit leading `VALUES` goes, so nested groups and
subqueries do not see them and `SELECT *` projects them. A definition with
`visibility: "private"` belongs to the caller that stores it, which any reader through
the query endpoint may do. The owner is the caller's name with its kind, such as
`user:bob`, so a user and an OIDC login of the same name are separate owners. Private
names are scoped by owner, so another caller learns nothing of them, and admins reach
them by naming the owner. The `queries.json` format bumps to 2 and keeps private entries
by owner.

### Online, transactional and historical full-text search

Live datasets can enable or reconfigure full-text indexing while writes continue.
Reconfiguration keeps the active index available until it installs the replacement.
SPARQL text searches see earlier inserts and deletes in the same write transaction.
Retained commits in the live generation support bounded text search, and a named
snapshot created with `text: true` keeps its own index across compaction and restart.
Persistent copies carry the active text settings. A copy taken during first enablement
has full-text search disabled until it is enabled on the copy.

### Optional pruning of rooted equality conclusions (item 1284)

With `SPARKLES_ROOTED_EQ_KNOWN=1`, rooted classification skips an equality rewrite
when the query context already holds the class assertion the rewrite would produce.
The partner scans check the run's bounds even when every candidate pair is skipped.
The development census still reaches the fixed cap on the historical bound cases
when they take the rooted route.

### Shared root atom experiment (item 1410)

A prototype reused exact root atoms across contexts and kept their private inferences,
late registration and predecessor replay. Both development files still exceeded
524,288 conclusions on the diagnostic rooted route. The prototype was reverted and the
[experiment record](docs/PERFORMANCE-EXPERIMENTS.md#reasoning) retains the findings.

### The marker repair on by default in rooted runs (items 1231 and 1247)

A rooted run now repairs the delivery of conditional ground facts about individuals by
default. `Limits::rooted_marker_repair` is true, in the filtered mode `129` of item 1250,
and `Limits::rooted_decline`, the partial check that withdrew answers which could miss such
facts and also withdrew complete ones, is false. The measurement covers 18,916 generated
input files in 33 sets, 18,870 of them with a usable HermiT 1.4.5 reference. Each runs on
one thread with the cautious strategy and with four threads requested with the eager one,
which a rooted run with the default steps saturates on one thread. The parser rejects 690
files of two sets in both configurations and in every build, 1,380 rows in all, which
leaves 36,360 result rows, 18,180 for each configuration. On them the default rooted run
claims 34,810 answers against 32,674 for the previous default and loses 3 to the work
bound. Its answers differ from HermiT's only on s2-g2-150, as every earlier setting's did.
Against a run with both the repair and the check off, over the answers that both claim, the
repair derives 3 to 13% more conclusions and holds 2 to 5% more estimated memory on the
larger generated corpora, and 1.96 and 1.26 times on the fixtures built for orders of
arrival, of which the previous default claimed none. Runs with `--no-dl-steps` on four
saturation workers give no answer that differs from HermiT. Item 1337 follows the cost of
the notices that make most of the added conclusions, and item 1251 the family whose nested
conditions pass the work bound with the repair. A run that sets the repair off should set
the check on, which the tests of the check now do.

The repair's state moves out of the contexts into a table that a run makes with the
repair's first use, and a context names its slot in the padding of its Tier D state (item
1247). A rooted run without the repair allocates nothing for the repair and charges 8 bytes
less for each context with constants. A run with the repair charges the table, a slot for
each context that holds repair state and the state itself. On the generated corpora that
adds a median of 0.03% and at most 512 bytes to the peak estimated memory. The repair's
handlers take a context's state out of its slot for their reads and changes and put it back
when they are done or unwind. A context's first slot is admitted with the table's lock
released, so the caller's memory callback never runs under it, and a worker that loses the
race to make the table frees its own before it gives the charge back.

### Backup repository copy, vocabulary chunking and S3 retention

The repository library copies and verifies snapshots between repositories and
rekeys blobs when the destination is encrypted. New repositories can opt in to
FastCDC for vocabulary files. S3 repositories can select a blob storage class and
enforce Object Lock on manifests and their referenced blobs. Garbage collection
reports retention and partial deletion failures.

Held backup leases renew with conditional updates, open-file mtime updates on
local filesystems, or overwrites on single-writer object stores. Restore and
verify stop with `repository-locked` when a lease is lost or expires.

**Format.** Repositories using these layout options write format 2 markers. A
chunked backup requires the `fastcdc-2016/1` manifest feature. Readers continue to
accept format 1 repositories and raw and LZ4 blobs.

### Dataset-local index settings

The `index` settings kind controls vocabulary compression and predicate patterns for
future bulk builds and compactions. It supports front coding, optional FSST, and a
boolean pattern switch. The CLI, HTTP API and embedded Rust handles read the saved
policy without relabeling existing generations. Builds without the native zstd
feature continue to refuse zstd input.

### Rooted classification keeps the Horn share (item 1286)

A classification with `Limits::rooted` and without `Limits::counting` no longer trades the
axioms that the Horn rules take for the disjunctive axioms that the rooted rules take.
Before Tier D normalizes anything, a rooted run checks whether its rules would leave out a
Horn axiom only for lack of counting, such as a functional or inverse-functional property
or a minimum above one, that the Horn rules take. When one would, every axiom outside
OWL 2 EL goes to the Horn rules, as in a run without the option, and the disjunctive axioms
are left out and reported instead. An axiom that both rules leave out, such as a minimum
above 64, or that the rooted rules leave out for another reason, such as a self
restriction, keeps the rooted run's disjunctive axioms. The check changes nothing in the
classifier's interner and polls for cancellation, so a refused run interns what the default
run interns. On the item's fixtures and the new regression ontologies it answers, falls
back or stops as the default run does under memory budgets, with partial answers or not.
Over item 805's rewriting the Horn rules are asked about the original axioms, so a Horn
piece of a rewritten disjunctive axiom keeps the rewriting. The four `dl603` fixtures
`mixed-031`, `sroiq-017`, `sroiq-030` and `sroiq-032` now give the default run's answer,
and `sroiq-030` and `sroiq-032` are inconsistent as HermiT finds them. Across the 640
`dl603` fixtures a rooted run misses 1,225 of HermiT's subsumptions against 1,349 before. A
run asked to count that passes its bound still starts again without counting and leaves
those axioms out.

### Functional-style operands and rooted irreflexivity

The functional-style reader accepts repeated class union and intersection operands
after checking written arity. An expression with one distinct operand reduces to that
operand.

Opt-in rooted classification takes simple irreflexive properties beside nominals and
individuals. It detects explicit loops and loops closed by equalities, including on
inverse roles and subroles.

### Shared ground reasoning in rooted runs (item 1061)

A rooted run with `SPARKLES_ROOTED_SHARED_FACTS=1` now forwards a unit the root delivered
to a context on to that context's predecessors as the root's own delivery, in place of
Pred. The context's copy takes the root's identifier when the root's delivery arrives,
also after the context sent a copy of its own by Pred, so the predecessor takes the unit
once, however many successors send it and in whatever order, and applies the shared-facts
rule to it. On the forwarding build measured before the canonical-ID arrival-order fix,
ore_ont_14924 drops from 5.07 million to about 324,000 derived conclusions on
one thread and finishes within the rooted bound with HermiT's taxonomy.
`SPARKLES_ROOTED_FACT_FORWARD=0` turns forwarding off. Shared facts, constant merging
(`Limits::rooted_merge`) and the per-class rooted bound stay off by default, and 36
generated ontologies with keys or the universal property and ore_ont_15803 still pass the
bound, as roadmap item 1061 records.

### Rooted counting applies at-most restrictions at individuals

The opt-in rooted counting classifier now derives equalities between the values of a
named individual or a successor term of an individual wherever the restriction, edges
and qualifiers hold together. A query can use a merge that depends on its class without
exporting that equality as an unconditional fact. This repairs missing subsumptions in
the generated at-most and qualified at-most cases and preserves the consistent answers
for compound qualifiers from item 897. In the corpus comparison, 302 previously
complete configurations reached the work bound and fell back, 118 on the at-most set
and 184 on the qualified set.

### A persistent ordered map in place of `imbl` (item 1152)

The predicate statistics of a delta and the control keyspace are kept in a persistent B+ tree
map that copies one path from the root to a leaf for each write, and the rows that commits add
to the spatial index after its overlay are kept in a persistent append-only vector. Snapshots
still share every unchanged node. The `imbl` crate is no longer a dependency, and the
`THIRD_PARTY_LICENSES.md` files no longer list it or the crates that only it used. The JVM library's
notices take the MPL-2.0 text that UniFFI needs from the crates of the server binary, since no
crate that the library links ships it any longer.

### Floor-cache bypass for string pairs that rarely repeat

Order comparisons of two columns of stored strings skip the per-query floor cache when
few of its lookups hit. The first eligible comparison estimates from a sample how often
its strings repeat and defers the floor table when the estimate predicts fewer than one
hit in eight lookups. Between later comparisons, or between the parts of a large one, the
cache bypasses the table when the lookups since its last check hit less often than that.
The check needs at least 2,048 lookups. It skips a pass in which the table grew, and a
table that the estimate sized above the first table's size must first serve lookups
numbering half its slots. A bypassed comparison reads the two keys directly through the
vocabulary's checked single-key walk, with scratch that each worker reuses and admits
again only when it grows. While the cache bypasses the table, every fourth comparison
probes the floors again, so inputs whose strings repeat in later batches return to the
cache. A floor lookup uses the common
prefix length that both vocabulary codecs store and reads the preceding key only at a
block boundary. Answers are unchanged, and the memory budget, cancellation and deadlines
still apply to the bypassed comparison. This implements roadmap item 1088, which stays
open until the forge confirmation of `str-pair-colleague`, `str-pair-names` and
`str-pair-lt` completes.

### Hierarchical memory budgets for reasoning and views

Reasoning, ontology reads and maintained views share the dataset's query memory pool.
Retained ontology, classification and DL query results carry credit for as long as
their admitted handles live.

- **Rust compatibility.** `Opened::ontology` now uses `Arc<SharedOntology>`.
  Borrow the original `read::Ontology` with `AsRef`. `Classified::excluded` now
  uses `Arc<ClassifiedExclusions>`. Borrow the exclusions with `AsRef`.
  The new types keep the credit through Arc clones. `AdmittedEntailmentDiff` and
  `AdmittedDlQueryAnswer` provide shared ownership of admitted output. The existing
  diff and DL query methods still return application-owned values.

### The OWL modules' pass in the classifier's memory budget (item 1277)

The modules' pass that decides which classes are incomplete when a classification left
axioms out now admits its index, its extractions and its lists against the classifier's
memory budget and the pool's grant before each growth, as the saturation is admitted.
The new `Stats::coverage_memory` reports the pass's own peak, which raises the run's
admitted peak in `Stats::peak_memory`, and the held estimate grows only by the list of
incomplete classes. The walk of each axiom, its literal checks included, is admitted
before it allocates, and the extractions no longer check literals again. A
classification whose pass or list merge the budget or the pool refuses fails with the
memory error, and a `partial` one answers with every class incomplete, the consistency
unknown and `coverageStopped` set. The pass polls the deadline and the cancellation every
4,096 axioms while it counts and indexes the axioms, marks the left-out ones and checks
the terminology's gates. `Stats::coverage_stopped` now also covers that refusal.

### Growing ground conditions with the selection off (item 1250)

The F24 specification now records a conditional completeness argument for the cut of
ground-bodied clauses in rooted runs with the selection of ground body literals off, and
names the obligations it leaves open, which stay with item 1220. On 104 generated input
files around g1-051_p0012 configured with a 4 million conclusion limit, every file except
C4 finishes with item 1231's repair off, and every complete rooted disjunctive answer
agrees with HermiT in every mode of the repair. The containment test adds the generated
files H1 and U2, which fall back without the cut. Item 1324 follows the cut's cost on
part022 p01 and the fallback on C4. This completes roadmap item 1250.

### A closure check of the Pred replay

Unit tests check after saturation that Pred, run again with every clause a successor
sent and every restriction that reaches it, gives nothing that the context does not
already hold. With item 1229's replay of late restrictions the check found no open
context on the generated and fixture sets. Disabling the replay exposed inferences
that the late restrictions left out. Item 1229 tracks the proof for all arrival orders
and for ground counting under the rooted selection and delivery rules.

### One meter for the marker repair and the rooted premise lists (item 1280)

Tier D's rooted rules and the marker repair of item 1231 read their premise lists through
one meter, which checks the run's work bound, memory budget, deadline and cancellation once
every 1,024 reads, with the count since the last check shared across an activation and a
wide read split at each check. It reads the premise lists of a returned clause, the copies of
their premises and their pruning on initial arrival and on a late premise's replay, the index
of a returned clause and of a clause that the root offers, and Hyper's, Join's and the root
fact offer's premise lists, partners and scans on the default path. A check that stops the
meter ends the scan that made it at once. An initial return checks the bounds in full before
it derives, as a late replay's batch does. The diagnostic's redundancy test reads through a
meter of its own, which checks the deadline and cancellation and counts separate deficit
work. The new reads charge nothing to the work bound, so the counts of derived conclusions do
not change. A returned clause admits the buffer of its lists' sizes before it makes it and its
premise lists exactly before it builds them, and its product that is not ground charges its
own tables as they grow in place of the upfront bound, which could exceed them more than a
thousand times. Scans and copies of a wide premise, side or head read in spans that meet the
checks as they go, and the diagnostic's search of a head for an equality's inequality reads
through its meter. A test harness grows each input dimension of the metered steps and asserts
at most 1,024 reads counted and at most 1,024 reads made between two checks. Item 1323 follows the scans that the meter does not
read.

### Strict term decoding in SPARQL update, extension, service, planner and RDFS callers

Term and value decoding in SPARQL UPDATE, ARQ property functions, registered property and aggregate extensions, custom aggregates, hybrid search, history service, path search, vector top-k, remote SERVICE and LATERAL enhancers, GeoSPARQL planner rewrites and aggregates, planner range and lexical probes and RDFS schema and explanation decoding now uses checked decode helpers that enforce live cancellation, deadline and memory controls while keeping decoded-output credit alive across multi-term operations. Plan and error diagnostic rendering decodes terms through `plan_term` so describing a plan never latches a decode refusal, and RDFS explanation keeps its answer memory limit separate from its decode workspace accounting. This lands the first wave of roadmap item 1308.

### JUnit evidence for reused gate test passes

The batch gate verifies a cached Rust test pass against the original gate's retained
JUnit report and manifest. The replayed log links the receipts, including when an
earlier run's output has been archived. This completes roadmap item 1094.

### Arbitrary-precision `xsd:integer` and `xsd:decimal` evaluation (item 1065)

SPARQL expressions, comparisons, arithmetic, unary operations, rounding functions, casts,
`ORDER BY`, range filters, aggregates, maintained views, ShEx digit facets and the reasoner
now evaluate `xsd:integer`, derived integer types and `xsd:decimal` values beyond the
fixed-width `i64` and `oxsdatatypes::Decimal` ranges using bounded arbitrary-precision
representations capped at 4,096 significant digits and 4,096 fractional digits, while
keeping ordinary fixed-width values on their existing fast paths. `ORDER BY` compares
non-NaN numbers by their exact mathematical value across integer, decimal, float and double
types so sorting and top-k selection stay transitive, while `FILTER` keeps XPath numeric
promotion. Float and double casts to `xsd:integer` and derived integer types truncate the
binary floating-point value directly.

- **Format.** The derived numeric vocabulary sidecar `gen-*/vocab.num` moves from magic
  `SPKVNUM3` to `SPKVNUM4` so out-of-range integers and decimals record `UNKNOWN` rather
  than `NOT_NUMERIC`. Older `SPKVNUM2` and `SPKVNUM3` files are ignored on open while queries
  decode from the vocabulary, and compaction or `sparkles vocab-index` rebuilds `SPKVNUM4`. The
  incremental-view compiler version moves from `f13-phase2-4` to `f13-phase2-5` so
  pre-upgrade view checkpoints rebuild under the new numeric semantics and arbitrary-precision
  `SUM`/`AVG` state checkpoints and recovers cleanly.
- **Compatibility.** In the public Rust surface (`sparkles::sparql::value`), `Value` adds
  `BigInteger(BigIntValue)` and `BigDecimal(BigDecValue)` with opaque canonicalizing
  wrappers, `Num<'a>` gains a lifetime parameter, and `NumConst` implements `Clone` rather
  than `Copy`.
### Prepared and evidence views no longer leak raw snapshots, masks or bound policies

`PreparedView::{snapshot, access}`, `BoundEvidenceView::{snapshot, shared_snapshot}`,
`Snapshot::{mask, counts}` and `access::triples::apply` are now crate-private so callers
cannot retain uncredited masked snapshots, access masks or bound `GraphAccess` policies
past their owning `Preparation` or `BoundEvidenceView` reservation (roadmap item 1307).
`GuardDecision::exempt_controlled` now receives a scoped non-escaping `GuardSnapshot`
instead of `&Arc<Snapshot>`. Checked callers now use `BoundReadSource`,
`BoundEvidenceView::prepare_view`, `Reads::{from_prepared, from_evidence}`,
`WriteTxn::prepare_read_view` (returning a writer-scoped `PreparedTxnView` and
`ScopedQueryResult`), and non-escaping read-only accessors on `PreparedView` and
`Snapshot`. `CountCache` stores non-owning weak references in separate controlled and
legacy mask tables alongside weak visible-graph entries, with best-effort drop-time slot
eviction and dead-entry pruning so legacy callers cannot acquire paid controlled masks
and masks do not outlive their active holders. `GraphAccess::bound` records the view
identity it resolved guards against, and checked read paths and facade evidence readers
validate top-level and nested rules, accepting the matching view and refusing another
commit, store, uncommitted view or masked derivative. GraphRAG evidence runs and MCP
memory recall now read evidence views through `BoundReadSource` under the call's grant or
dataset query pool while preserving the configured query memory budget and evaluating
recall conflicts against the reader's state rather than live `HEAD`.

### Tier D pre-admits memory growth and uses a deterministic input allowance

Tier D classification now pre-admits clause-store, literal-interner, context-state and
product-table growth against the memory budget and reservation callback before allocating,
streams rooted initialization directly through clause derivation instead of buffering one
collection across constants and `owl:Thing`, and includes the rooted literal interner in
retained classification memory (roadmap item 1291). The discretionary memory allowance for
Horn and Tier D runs now depends on logical input size rather than container capacities, so
it stays identical across single-threaded and multi-threaded normalization while the hard
memory budget and caller charge callback continue to observe actual retained capacities.

### Disjointness and inequality axioms preserve repeated operands

`DisjointClasses`, `DisjointUnion`, `DisjointObjectProperties`, `DisjointDataProperties`
and `DifferentIndividuals` now keep repeated operands in a sorted `Multiset<T>` instead of
deduplicating them into a `BTreeSet<T>`, so axioms such as `DisjointClasses(:A :A)`,
`DisjointUnion(:C :A :A)`, `DisjointObjectProperties(:p :p)`,
`DisjointDataProperties(:d :d)` and `DifferentIndividuals(:a :a)` retain their semantics
across the functional-style, RDF and JSON codecs, Manchester's four binary disjointness and
inequality forms, entity accessors and the classifier, as roadmap item 1314. Structural
equality, ordering, hashing and serialized output remain order-independent, and
equivalences, unions, intersections, `SameIndividual` and `HasKey` continue to deduplicate
with `BTreeSet<T>`. In the classifier, repeated class and property operands force the
repeated class or property empty within each tier's existing rules, repeated individuals make
`DifferentIndividuals` inconsistent, and Horn shape detection and normalization reduce
repeated `DisjointClasses` and `DisjointUnion` members without escalating Horn ontologies
to Tier D. In Rust, callers that construct the five `AxiomKind` variants directly from a
typed `BTreeSet<T>` now convert with `.into()`, and `Ontology::disjoint_unions` now returns
`Vec<Multiset<ClassExpression>>`; `Axiom::disjoint_classes` keeps its generic signature.
### Rooted rewriting kept when an ontology becomes Horn or EL

When item 805's rooted rewriting turns every non-Horn axiom into Horn or OWL 2 EL axioms,
such as a one-image `DisjointUnion` or two complemented disjointness members that merge to
one image, `Saturation::run` now keeps the lower-tier classification whenever every rewritten
axiom is taken (roadmap item 1313). Previously it discarded the result whenever Tier D did
not run and reported the original axiom outside the supported fragment. Kept rewritten
results preserve original-axiom counts, compute outside-EL statistics and chain range checks
from the original ontology, restore unchanged exclusions and hide all internal fresh classes
and the hub individual. When Tier D does not take the rewritten ontology, runs that stay
disjunctive or leave out any rewritten axiom still fall back to the original axioms.

### One result writer per format, with the engine's own SPARQL encoders

Roadmap items 828 and 243 write every SELECT, ASK and graph answer through one writer per
format, which takes an eager result and a cursor alike. Every writer keeps the bytes it
wrote before, so the responses that already differed between the executors, such as the
native document's graph layout, still differ, and item 1111 holds that change. The engine
now writes SPARQL TSV, CSV, JSON and XML SELECT results with its own encoders in place of
the sparesults writers, with the same bytes. SPARQL Results Thrift moved from the server
into the library and streams from a cursor in the same bytes as the eager answer. A
streamed Thrift request no longer answers `501`, and `auto` no longer runs every Thrift
request eagerly.

The result buffer records where each row ends instead of checking the row count at every
write, and a streamed body counts a row once the transport has handed over the bytes up to
its end. A body whose last send fails therefore no longer reports the rows of that unsent
chunk. In per-request instruction counts on `wally` at 1.05M triples, native JSON
`optional-chain` runs 0.894 of the base's instructions eagerly and 0.888 streamed, and
`export-500k` 0.888 and 0.870. In the counts of their commits, the SPARQL encoders run
`export-500k` in 0.93 and 0.89 of the sparesults writers' instructions in TSV, 0.93 and
0.90 in CSV, 0.37 and 0.30 in JSON and 0.51 and 0.44 in XML, eager and streamed. Item 1195
holds the per-row cost of the whole-row output that the next paragraph describes.

Each row now reaches the response whole. A row that passes the result-size budget before
the response starts answers `507` in every SELECT format and both executors, where SPARQL
JSON and native JSON in streaming answered `200` with a cut body. A `507` before the
response starts logs no rows. A row longer than the 8 KiB buffer in TSV, CSV, native JSON
or Thrift is assembled in a scratch buffer that is charged to the query's memory, so a
tight memory budget can answer `507` where it answered `200` before. The buffer, its
scratch and its record of row ends grow under the same charge, which admits each growth
with the old allocation that a moving reallocation holds beside the new one. Whole-row
admission can also move a refusal earlier, so a two-cell XML row with a 70 KiB and a 20 KiB
literal can answer `507` where sparesults committed the response and cut the body.

In the Rust library, `sparql::results::write` takes a `Source`, `WriteOptions` and a writer
and replaces the public `_counted` writer functions, such as `write_solutions_counted` and
`write_cursor_graph_counted`, which are removed. The uncounted functions such as
`write_solutions` and `write_cursor_graph` keep their signatures, so the bindings and the
CLI do not change. `write_with_completion` runs a callback once after a successful write
and its final drain, so a caller can check a `LimitedWriter` with `check_completion` for a
cancellation that is due. `RowCount` and `RowLedger` carry the row counts.

The HTTP streaming path also removes per-chunk idle timer wakeups, waking the stream timer
only when the idle deadline starts, moves earlier or enters a terminal or aborted state,
and raises `SwitchWriter`'s bounded stream channel from 4 to 16 entries (`CHANNEL_CAP =
16`). Post-switch chunks are at most 64 KiB, while a threshold-driven switch queues its
initial buffer as one entry (up to `STREAM_AFTER` + 1 byte before the remaining 15
chunks). That trades up to 768 KiB more queued payload per active streamed response,
released when the stream ends or aborts, so decoded cursor batches can enqueue without
stalling the producer when queue space allows. On quiet `atlas` at 10.5M triples with 12
threads, native streaming runs `export-500k` at 0.3710×, `optional-chain` at 0.9420×,
`order-by-full` at 0.7782× and `star-join` at 0.8508×, and with one thread
`optional-chain` runs at 0.4381× in streamed SPARQL JSON and 0.5691× in streamed XML while
`long-literal` runs at 0.4234× in streamed SPARQL JSON. All 1,274 W3C streaming
conformance tests pass.

### Streamed SERVICE, text and history readers with non-materializing timestamp lookup

Explicit streaming execution now serves SERVICE without SILENT, unbounded constant-query
text searches and unbounded history queries through resumable page readers, as part of
roadmap item 829. Checked history cursors honor cancellation and absolute deadlines
during both paging and read-only timestamp lookup, and `ReadOnlyLog::commit_at_time`
validates frames, metadata, term framing and quad term references in place without
materializing term payloads. Across all 26 cells of the history timing matrix on `forge`
for `2233637a..01b46ba1`, checked first pulls on archived ancestor logs ran 9.9% faster
on `ancestor-one` and 15.1% faster on `ancestor-two`, while the writable history cases
stayed within the 2% bound at +0.46% to +1.13% and are tracked under roadmap item 1074.

### Default OWL classification derives named domains of top-object-property chains

The default OWL classification path now derives named-domain consequences of two-link
OWL 2 EL property chains ending in `owl:topObjectProperty` when the ontology stays within
OWL 2 EL without datatype-checker components. When both links are `owl:topObjectProperty`,
every live context derives the named domains of the chain's head property and its
superproperties. When the first link is an ordinary non-empty, non-universal object
property, every source context with an edge under that property derives those named
domains. The rule table is bounded at 4,096 domain and rule rows under the classifier's
memory budget, polls cancellation and deadlines, and preserves shared `Found`-row
ownership and private-world teardown refund ordering under pooled paid admission. Explicit
EL-only mode (`Limits::el_only`, `ClassifyRequest::el_only` and `--reasoner ELK`) and
rooted runs are unchanged. The chain axioms remain reported as used in part while general
composition through `owl:topObjectProperty` remains open under roadmap item 663.

### Streamed conditional merge OPTIONAL tests eligible pairs before copying output

The cursor's conditional merge OPTIONAL now enables `merge_pair_conditions` by default
for partial progress on roadmap item 570. When both sides share only the merge key, the
query references no registered scalar, aggregate or property function, and the condition
has no observable side effects, volatility, timezone reads, SERVICE calls or unrecognized
IRI functions inside EXISTS, the merge evaluates the condition on the pairs decided by
the loaded right batch before copying output rows. Runs that cross a right batch, left
rows whose pairs exceed a batch, spooled runs and ineligible conditions keep the
post-copy path. Merge buffer memory can rise by at most one output batch and its
pair-test scratch, while the condition's own evaluation charge stays outside that bound.
Automatic execution still keeps an OPTIONAL whose condition holds an EXISTS eager until
the streamed-to-eager comparison and item 1105's unified merge-order derivation finish.

On quiet `atlas` at 10.5M quads with one Rayon thread and forced streaming across six
A, B, B, A rounds (4,320 timings and 360 answer checks, all five queries agreeing), the
integrated candidate merging `445a7f11` into `fc7b0bb9` (tree `40c5aaaf`) reduced
`knows-fail` to 0.7375 of base time (145.41 against 197.15 ms), `knows-exists` to 0.7720
(130.64 against 169.22 ms) and `knows-mixed` to 0.9341 (603.50 against 646.09 ms), with
switch on/off ratios of 0.7491, 0.7880 and 0.9391 and every round improving in both
comparisons. The same-binary check ranged from 0.9991 to 1.0008 and `class-exists` stayed
neutral. Streamed `class-fail` increased by 0.59 ms or 0.78% against `fc7b0bb9` (76.71
against 76.12 ms, round-paired 95% interval 1.0060 to 1.0112) while its switch on/off
ratio was 1.0005 (0.9976 to 1.0074), which item 1143 tracks for recovery or layout
attribution by the end of Batch 57.

### A classification is complete only for the whole ontology

`complete` in a classification answer now means complete for the whole input ontology, as
HermiT and the OWL API read an answer. It was true before when the run left axioms out
that `excluded` listed, which is ELK's convention, and that meaning moves to
`completeForTaken` in the wire answers and `Classification::complete_for_taken` in Rust.
`partial` and the dataset's retention now follow `completeForTaken`. `incomplete` and a
`consistency` of `unknown` no longer imply a stopped run. A run that left axioms out lists
the classes whose bottom-locality module holds one of them in `incomplete`, keeps every
other class's exact superclasses, and makes the consistency `unknown` with every class
incomplete when a left-out axiom could make the ontology inconsistent. A classification
without `assertions` counts any assertion with logical content that it did not read as
left out under the rule `assertion-not-read`, so an ontology with individuals answers
incomplete, with every class incomplete and the consistency `unknown`, until it is
classified with them. A class that only such an assertion names shows only through
`complete` and that entry. A triple that maps to no axiom, such as the domain of an
undeclared property or a class assertion of a blank node that no triple describes, is
counted in the new `unmapped` statistic and leaves the answer incomplete in the same way,
also in a classification later in a ROBOT chain (roadmap item 1276). The
new `strict` option, `--strict` on `sparkles ontology classify` and `--strict true` on
ROBOT's `reason`, `reduce` and `materialize` refuse an incomplete run with the error
`classification-incomplete`, HTTP 422. ROBOT's commands are strict by default with
`--reasoner hermit` or `jfact`, and `--strict false` turns that off. The answers' stats gain `coverageMs`,
`coverageOver`, `coverageStopped` and `unmapped`, the answer lists the first 100 such
triples in `unmappedTriples` with `unmappedTruncated`, the kept classification's outcome gains
`unmappedCount`, a classification does not count a typing as `rdf:Property` alone, which has no logical content, and the content fingerprint of a retained
classification is version 2, as roadmap item 1271.

### Rooted runs keep the disjointness of members that the rewriting merges

The rewriting of item 805 gives `∃top.A` and `≥1 top.A` the same image, and `≥0 top.X`
the image `owl:Thing`, so two members of a `DisjointClasses` or `DisjointUnion` axiom
could become one and the axiom was dropped. A rooted run of `DisjointClasses(∃top.A,
≥1 top.A)` with `K ⊑ A` answered A and K satisfiable where HermiT finds them empty, and
`DisjointClasses(owl:Thing, ≥0 top.X)` came out consistent, with each run reporting itself
complete. The rewriting now makes an image of more than one member empty and keeps the
disjointness of the distinct images, as roadmap item 1304. The report of the axioms
left out names every original axiom that a left-out rewritten axiom stands for, where it
named only the first, and no longer drops an axiom that the ontology states unchanged.
Runs without `Limits::rooted` were not affected.

### Views keep ORDER BY with LIMIT as an ordered window

A view or live query whose SELECT has `ORDER BY` with `LIMIT` and `OFFSET` no longer
evaluates its whole query again at every commit that touches it. It keeps the best
`k + m + max(k, 100)` rows in order, promotes the next row when one leaves the window and
refills the reserve from its input when it runs out, as roadmap item 419. A live query's
rows now carry a `position`, its diffs list the rows that leave with their old positions
and the rows that enter with their new ones, and `view:read` returns the window in order.
Ordered live queries no longer merge diffs under `coalesceMs` and resume with a `reset`.
The view compiler's version changed, so every existing view is built again once after the
upgrade. The inner nodes of a view's property paths now take hidden names that no query
variable can spell, so a query variable named `?__incr1` keeps its own binding (item 549).

### The ontology editor's head no longer waits for the whole mapping

`GET /$/ontology/{ds}?view=head` answers the summary's header, entity counts, graphs,
imports and closure from index reads, without mapping the ontology into axioms, and the Rust
JSON `summary` operation and Python's `summary()` take the same `view`. The ontology editor
reads the head when it opens, and its Header tab and **Count the axioms** read the full
summary. The head answers only when an allow-list shows that no other triple can change its
answer, and otherwise opens the ontology, so its values always equal the full summary's. On
`wally` its first call takes 9.6 ms on ChEBI lite and 25.1 ms on a taxonomy of 1 million
classes, where the full summary takes 2.77 and 5.63 s, as roadmap item 735.

### The matrix flags of batches 49 and 50 did not reproduce in a same-day run

The forge matrices of b47b582b and 0779d666 ran `order-by-full` and `optional-chain` 1.3 to
1.8 times as long as the matrix of 6dbf2a08 at 10.5M triples with 12 threads. A same-day
run of all three matrix binaries in that cell, through the unmodified matrix harness in six
invocations, ran `order-by-full` in 103 to 109 ms and `optional-chain` in 25 to 27 ms in
every build. These times are below those of the 6dbf2a08 matrix, apart from streamed
`optional-chain` at up to 1.010 times its time, so the flags did not reproduce in this run.
Their cause is not known, and roadmap item 1267 holds the flags of the other cells. The
same run finds small costs of item 1136 of 2.5% to 3.4% on `class-predicate-list` and
`class-predicates` in both modes, which item 1255 records.

### The classifier takes anonymous individuals

The OWL classifier left out every axiom that held an anonymous individual, and dropped
anonymous members of `SameIndividual` and `DifferentIndividuals` without a report. On the
ORE 2015 DL development set that left out 2.8 million axioms in 55 files, most of them
`oboInOwl` reifications. Each anonymous individual is now a fresh individual of the run,
as OWL 2's semantics reads it and standard reasoners classify it, so consistency accounts
for its assertions and no answer names it. A key does not bind it. Class assertions of a
named class whose anonymous individual occurs nowhere else share one individual for each
class. Thirty of the 55 files now leave nothing out, and the taxonomies of the 29 with a
HermiT reference equal HermiT's. An ontology whose only individuals are anonymous now
counts as having individuals, so a run that is not rooted leaves its disjunctive axioms
out instead of its assertions. This is roadmap item 1281.

### An inclusion in a top property keeps no ontology from the disjunctive rules

`SubObjectPropertyOf(r owl:topObjectProperty)`, in any of its subproperty forms, and
`SubDataPropertyOf(d owl:topDataProperty)` hold of every ontology. The classifier interned
the top property for them, which closed the disjunctive rules and the rooted run, and
in six files of the ORE 2015 DL development set it was one of the things that did. It now
takes them as axioms that add nothing, as roadmap item 1282.

### Rooted runs with keys left after their rewriting no longer panic

A rooted classification whose only individuals were in axioms outside OWL 2 EL, with a key
over object properties that item 805's rewriting declined, exited with an internal error
in the disjunctive rules. The rewriting declines a key past its bound, beside data, the
bottom property or a construct it cannot rewrite, and in an ontology with a name that has
the prefix of its made-up names. Such a run is now not rooted and gives the answer of a run
without the option, which leaves the axioms with individuals out and reports them. Rooted
runs that completed before give the same answers, except that some now take axioms they
used to leave out and derive the subsumptions those axioms give. Roadmap item 1265.

### The disjunctive rules reduce their automata

Roadmap item 712 reduces the automata by which the disjunctive rules unfold universal and
negative existential restrictions on properties that chains or transitivity reach. Before
the unfolding, the states that accept the same words become one, and a transition goes
when another from the same state into the same state has a superproperty of its property,
as the Horn rules already did. The rules apply a universal to every link under its
property in both directions, so a state stands for the same restriction after either step.
`Limits::dl_automata` and `SPARKLES_DL_AUTOMATA` select level 0 or 1 for a comparison. On
`atlas` BioTop, `ore_ont_12141`, classifies in 31.0 against 56.2 ms on one thread, a
median paired ratio of 0.552, and in 14.3 against 23.7 ms on four, 0.599, with half the
work and about 40% fewer estimated bytes. The taxonomies are equal at both levels on
the development and final files of the ORE 2015 DL sample and on 208 new fixtures checked
against HermiT and Konclude. An earlier experiment had attributed BioTop's halved work to
schedule noise, and the experiments page now records the correction.

### The Horn rules leave out range universals that the links cover

A range of a property that chains reach became a universal restriction on `owl:Thing`,
which every context of a run with the Horn rules held and unfolded. Roadmap item 693 leaves
it out when every path of the property ends with a link whose property or a property above
it has the same range, since the ranges on the links then give it, as F24 argues. On
`ore_ont_14817` and `ore_ont_9663` the rule leaves out 6 of 6 and 13 of 16 such universals,
and on `atlas`, without the disjunctive attempt and against the same binary with every
universal kept, the two files classify in a median over five paired rounds of 0.942 and
0.955 times the time on one thread and 0.927 and 0.960 on four, with 8.2% and 7.2% fewer conclusions and about 60 and 50 MiB
less memory. GO is unchanged. `ore_ont_7646` classifies within 8 GiB on one thread with the attempt bounded at 1, with
219.2 million conclusions against 398.7 million. The index also gives the sources of the
links of negative existential restrictions that an unfolding makes positive the ranges of
their properties' inverses, which the argument needs. Those rules add conclusions on 27 of
3,537 generated ontologies and on none of the 389 files of the sweep, and change no
taxonomy. `Stats::horn_ranges_left_out` and the `hornRangesLeftOut` field of
`el_classify` count the universals left out, and `SPARKLES_HORN_RANGES=keep` keeps them
for a comparison.

### Cold small scans at 1.05M measured again against Fluree

Sparkles at b47b582b and Fluree 4.2.2 were measured cold in one run on forge at 1.05M
triples, as roadmap item 1270. Sparkles leads all eight measured cold queries, including
the five that the October run counted as losses to Fluree, with `count-all` at 2.1 against
19.2 ms and `distinct-obj` at 1.8 against 19.3 ms. With a 1 s pause between readiness and
the request, Fluree leads `count-all` at 2.8 against 10.1 ms. After the pause Sparkles' one
vocabulary read takes about 8 ms, which is consistent with forge's NVMe drive waking from a
low-power state, and item 572 now records it beside the 10.5M case. Fluree's first
request is fast on the restarts where its readiness check answers 0.05 s or more after the
start, as nearly every restart of the October run did, which is consistent with its October
`count-all` and `distinct-obj` medians of 2.2 and 1.6 ms. Its October `contains` and
`employee-docs` medians of 12.1 and 8.5 ms were not reproduced.
### The EL index stage checks the profile without allocating

Roadmap item 1269 removes allocations from the index stage of OWL 2 EL classification.
The profile check of each axiom walks it without allocating and falls back to the full
check, which copied each class and property IRI into a signature, only for an axiom the
walk cannot accept, such as one that may break a rule or one with data restrictions or
keys, which still allocate in that check, so the axioms left out keep their rules and messages. Normalization
looks up an object property's role by its IRI in a table of role ids. On forge
`ore_ont_13482` classifies on one thread in a median of 898 ms against 999 ms, and its paired rounds give a
median ratio of 0.871 of the base's time, with its index stage at 0.625, and ChEBI lite takes 0.964 on one and 0.956 on four
threads. GO's index stage is faster too, but its saturation moved with the code's layout
and the whole classification takes 1.0% longer on one thread, which item 1288 holds.
### The reasoner's random closure sessions run as three tests

`random_sessions_derive_what_the_joins_derive` in sparkles-reasoner derived its six random
sessions in one test, which took 340 s to 480 s on GitHub's four-CPU runners and passed
nextest's limit of 600 s on 0779d666, beside other slow tests in its shard. The code was
not slower, since on `wally` the test took 140 s at both 0779d666 and b47b582b. The six
cases now run as three tests of two seeds each, `..._part_1_of_3` to `..._part_3_of_3`,
with the same seeds, checks and `SPARKLES_CLOSURE_CASES` setting, as roadmap item 1275.

### The Horn rules decide OWL 2 DL datatypes and data cardinalities

The classifier took only the data restrictions of OWL 2 EL and left out the literals and
ranges of `xsd:double`, `xsd:int`, `xsd:boolean` and the other datatypes outside the
profile, with data cardinalities, universal data restrictions, facets and
`DisjointDataProperties`. A datatype checker now decides these in the Horn rules, so two
values of a functional `xsd:double` property, a value outside an `xsd:int` range and a
string in an `xsd:boolean` range make an ontology inconsistent, as roadmap item 972. The
checker takes positive and negative assertions about named and anonymous individuals.
An ontology whose data stays within OWL 2 EL runs as before. Three answers change beside
the new decisions. In a run with a checker component, a `DatatypeDefinition` outside OWL
2 EL that the checker converts and a `DisjointDataProperties` axiom over the checker's
properties are used and no longer reported as left out. A case analysis over data values
that a context needs is reported as used in part, but not when the context, or the world
of the class it was found in, turns out to have no instance. `Stats::tier` reads
`Disjunctive` for a run whose only axioms outside the Horn rules are data unions,
enumerations of several values, complements on the left or higher data cardinalities,
which the Horn rules now decide. Keys over the checker's properties are reported as used
in part, and universal or maximum data restrictions on the left are left out.

### A kept EL classification over its memory budget starts again in full

A kept OWL 2 EL run counts the contexts it keeps and its own new state against
`max_memory` and the pool's grants, which a fresh run does not hold. Such a run that
passed its budget returned a memory error where a fresh run under the same limit
succeeded, and a repeated call failed the same way. It now starts again in full under the
same limits, as kept runs with the Horn rules or Tier D do, and charges the pool first
against what the kept attempt was granted, as roadmap item 1263. A run that a fresh run
could not finish either still fails with the memory error.

### A range that only a loop reaches is classified in full

A context with a role loop, from a self restriction or the Horn rules, takes the role's
range. The OWL 2 EL classifier registered a range as a positive
occurrence only through a positive existential on the role, so the existentials of such a
range had no successor contexts and its data restrictions no told subsumers. A full run
could miss a subsumption or an unsatisfiable class while reporting itself complete, and a
kept run could differ from a fresh one after an unrelated edit. The index now registers
every range, as roadmap item 1262. The taxonomies of `ore_ont_13482` and `ore_ont_9499`
are unchanged.

### Kept EL runs keep what their contexts take from the index

After an edit of class axioms, a classification kept by the EL rules no longer recomputes
the negative existential restrictions and disjointness members of every kept context,
which took about half of the invalidation's 105 ms on `ore_ont_13482` on `wally` for a
few dozen cleared contexts. A kept context renumbers its disjointness sets only when the
run's sets differ from the last run's, the invalidation's two reads of every context use
bit sets, and its scratch counts against the memory budget, as roadmap item 1256 records.
On `wally` with four threads an edit of `ore_ont_13482` takes 408.1 ms against 485.9 ms
before, and an edit of `ore_ont_9499` 138.6 ms against 146.6 ms.
`incremental_classify` also prints the resident bytes of the first edit's run. The
reasoning guide states the higher peak of a kept run, whose contexts stay live beside the
second build of the index, and roadmap item 1254 covers incremental normalization and
indexing, which items 590 and 664 now wait for.

### Incremental EL classification runs again after a change to a self restriction

An incremental OWL 2 EL classification could miss entailments after an axiom with
`ObjectHasSelf` was added, as roadmap item 1258 found. A negative self restriction gives
its class to every context with a loop by the role or a subrole, and a kept context can
have that loop from a self restriction on a subrole, a reflexive role or a chain without
holding the restriction that the invalidation looks for. With `r ⊑ s` and
`owl:Thing ⊑ ObjectHasSelf(r)` fixed, adding `ObjectHasSelf(s) ⊑ C` cleared no context and
left out `owl:Thing ⊑ C`, and a reflexive `r` with an added `ObjectHasSelf(r) ⊑ C` did the
same. A change to an axiom with a self restriction now saturates everything again, as a
change to an axiom with an individual does. Kept runs with the Horn or disjunctive rules
already started again after such a change, through the check of the tier when axioms
outside OWL 2 EL are in play and the comparison of the two indexes' tables. A new
differential sweep, `tests/incremental_sweep.rs`, compares kept runs with fresh ones on
edits of class axioms beside fixed self restrictions, reflexive roles, chains, ranges,
individuals and the top and bottom properties.

### FILTER NOT EXISTS builds its mask in one pass again

When the key set of a FILTER NOT EXISTS or FILTER EXISTS answers every row, the filter
maps the probe's answers to its mask in one branch-free pass, as roadmap item 1249's
repair. The probe and the mask were split in item 7's first phase, whose second loop
took a branch per row and made `not-exists` 15 to 21% slower in execution on forge
between bccc5f7b and 23626cdc. On `atlas`, a9a237b7 against 6dbf2a08, `not-exists`
executes in 0.87 to 0.90 times the base's time in every cell, by default and streamed, and
streamed `exists-join` in 0.95 to 0.99 times. Item 1252 bisects the eager `minus` and
streamed `optional-chain` readings against cc94ac7f, and item 1253 holds the small
costs that the counts and the timing found.

### Index columns and builder runs share one delta coder, and test hooks need `failpoints`

Storage consolidation Phase 5, roadmap item 832, gives the index's column frames and the
builder's run blocks one zig-zag delta varint coder. The run reader decodes each column in place
into the keys, which made the run decode about 4% faster on `atlas`. The on-disk bytes did not
change. The store's test hooks, such as `Store::set_clock`, `Spill::inject_fault` and the
vector and full-text pause hooks, now build only for tests or with the `failpoints` feature of
`sparkles-core` and `sparkles`. `parse_source` and `parse_source_into` share their first rungs
and one whole-slice parser. Before batch 46 two one-thread query cells read slower on `atlas`, while
on batch 46 the instruction counts of every benchmark query stay within their noise floor, so
roadmap item 1246 confirms the two cells on the matrix after the push.

### Late existential restrictions take the clauses their successor already sent

In a run that counts and in a rooted run, an existential restriction that reaches a
successor after the successor sent its clauses over the predecessor, as a unit derived
later or under eager expansion as a later edge into a shared successor, now takes Pred
with those clauses, as roadmap item 1229's repair. Such a run could report itself complete
and miss an entailed subsumption, and a rooted run that counted classified again without
counting where it detected the case. The repair is adopted on a measured gate of
generated and fixture ontologies without a proof, so item 1229 stays open, and the
cautious and eager strategies give the same taxonomy on that gate wherever both answer in
full. On the runs that answer in full with and without it, and where the run
without it agrees with HermiT, the repair adds 0.29% to the
derived conclusions of rooted runs that count, 0.47% to rooted runs without counting and
0.90% to runs that count without the root, and three generated ontologies now exceed the
bound on derived conclusions, which item 1232 follows. `SPARKLES_COUNTING_LATE_UNIT=1` keeps
the earlier containment, which now also covers rooted runs without counting, and `=0`
turns both off, for measurement.

### Rooted runs withdraw answers that a ground fact under a class may leave incomplete

With `Limits::rooted`, a run could report a complete answer that missed an entailment when
a fact that holds only under the queried class concerns an individual reached from
another individual. After its saturation a rooted run now looks for such a fact whose
condition cannot reach a context registered for one of its individuals. When it finds
one, it classifies again without the rooted rules, gives the default answer, which leaves
the axioms outside OWL 2 EL out, and sets `Stats::dl_rooted_declined` and
`Stats::dl_over_budget`. The `el_classify` report has `dlRootedDeclined`. The check
exempts the predecessors of the context that holds the fact, the individual's own
context, contexts that the root does not reach and the root's direct successors, and
those exemptions are not proved, so this is partial containment and roadmap item 1231 stays open for the
repair. On generated ontologies built around the loss, every miss is withdrawn. The check
also withdraws answers that were complete, between 2 and 38 per generated corpus of several
hundred to several thousand ontologies. `Limits::rooted_decline` set to false keeps the
rooted answer, and `SPARKLES_ROOTED_MARKER_DECLINE` chooses the check's tier or `off` for
measurements.

### The selection of rooted runs is on again with selected partners

With `Limits::rooted`, Hyper over `x` and Pred from a successor over a successor term of a
constant take selected clauses as partners, and the selection of ground body literals is
on again beside the Join exemption, as roadmap item 1220's repair. Generated ontologies
built around the two losses find none with the repair in runs without counting, and
every file that the run without the selection finished still finishes. With counting, one
generated ontology loses subsumptions with or without the repair, which is item 1229. The repair is adopted on that measured
gate without a proof of completeness, so item 1220 stays open. 48 of the 50 `shoi`
fixtures are exact again. The generated ontology s2-g2-011 and a version of shoi-022 with
its individuals merged, on four threads, pass the work bound where the run before item
1220 finished, and they are items 1227 and 1228. `SPARKLES_ROOTED_SELECT_GROUND=0` and
`SPARKLES_ROOTED_SEL_PARTNERS_X=0` turn the selection and the selected partners off for
measurement.

### The selection of rooted runs is off and Join is partly exempt from the ground restriction

With `Limits::rooted`, the selection of ground body literals and the restriction of Join
on ground inferences, two of the departures F24 records, could make a run that reported
itself complete miss an entailed subsumption or an unsatisfiable class. Rooted runs now
select no ground body literals, and a Join whose premise on the side of the head has no
ground body literal is exempt from the restriction, until roadmap item 1220 repairs the
selection. The completeness of the rooted run is
still not proved. shoi-005 and shoi-027 now pass the work bound and give the default
answer, with the axioms it leaves out and the fallback in its statistics, so 46 of the 50
`shoi` fixtures finish against 48.

### UTF-8 checks of key filters

The key filters that answer CONTAINS, STRSTARTS, STRENDS, STRLEN, REGEX and LANGMATCHES
on stored keys now check each key's UTF-8 through one helper. The helper accepts an ASCII
key with a word-at-a-time scan and passes other keys to the standard validator, so an ASCII
key no longer calls the standard library's validator, whose placement in the binary moved
`lang-filter` by up to 10% between builds. Malformed keys are rejected as before. On
stanley at 1.05M triples, `lang-filter` counts 0.75 of the instructions per request,
`regex-iri` 0.86, `contains` 0.98 and `advisor-sparse` 0.98, and the other screen queries
are unchanged. A key that is not ASCII pays one extra scan of its bytes before validation.
When every name and title of the same data ends in a non-ASCII character, which is the worst
case, `lang-filter` counts 1.026 of the instructions and `contains` 1.000.

### Cheaper disjunctive attempts, and a width limit on one thread

The pruning of the disjunctive rules' product lists compares sides by a signature and a
sorted merge, and the Pred rule no longer copies its lists for a fixed premise. The attempts
derive the same conclusions, and six of the largest classifications of the ORE 2015 DL
development set take 0.80 to 0.91 times the instructions. On one thread an attempt also ends at a product
of more than `Limits::dl_attempt_width` choices, 1,048,576 by default, so that
`ore_ont_14817` and `ore_ont_9663` fall back to the Horn rules after 0.5 and 4 million
conclusions instead of 22.4 million, in 25.6 and 51.1 G instructions against 584 and 700 G,
with the same taxonomies (roadmap items 990 and 1011). `el_classify --dl-attempt-width N`
sets the limit, and roadmap item 1225 follows why one thread makes such wide products.
On one thread on forge the two files classify in 2.3 and 4.9 s against 57.4 and 74.3 s, and
the other four in 0.86 to 0.91 times the base's time.

The rule of the Horn rules for a new universal no longer searches the context's universals
for a repeat, which a context never derives. On one thread on forge `ore_ont_14817` and
`ore_ont_9663` classify 2.1% and 2.4% faster, and GO 0.6 ms slower in 303 ms, which roadmap
item 1234 follows (item 693).

### Cursor operators for searches, calls and counts

The first part of roadmap item 829 runs text, hybrid, history, spatial and vector searches
over their input, remote LATERAL loops, whole-input searches and algorithm calls, bounded
leaves and `CountJoin` as cursor operators under explicit streaming, where they fell back
to eager subtrees before. Automatic execution keeps its earlier choices for these kinds
until a same-host A/B admits each one. A streamed count over a join that eager execution
counts from its pairs holds one batch where eager holds every pair, and a count over a
merge join on two or more variables still runs the eager kernel. The strict policy refuses
the forms that remain without a resumable reader, which the second part of the item
covers. On forge, the text, geo and vector scripts read within noise of the base except
eager `q6-touching-counties` and `q-ef-64` with one thread, which item 1162 holds, and
streamed `q9-star` with 12 threads, which a rerun against the tip's merge base put at
0.966.

### Closure operators in query-time reasoning

Demand sessions now close the adorned copies of transitive rules and of `prp-trp` with
closure operators seeded by their magic facts, the first half of roadmap item 521 and
Phase 2 of spec F23. A copy whose demand binds the subject walks forward from the values it
is asked for, one that binds the object walks backward, and one that binds neither closes
the relation, each emitting the facts its joins would derive. On forge the OWL2Bench(1)
queries q2, q7, q12 and q19 under `owl-rl` demand took 8.3 to 8.5 s instead of 113 to
117 s, with the same rows and about half the peak RSS. A run that derives list cells its
rules read starts again without the operators. `SPARKLES_DEMAND_CLOSURES=0` turns them off.
Roadmap item 1222 covers pairs derived for values the query did not ask for.

Within a run, an operator no longer walks a relation again for pairs other operators
merged, or once a copy that binds neither end closed the whole relation and no other edge
has arrived since, unless that closure left out the pairs from a value to itself and the
operator does not. At OWL2Bench(1) q12, the walks that merged nothing read 1.3 million edges
instead of 21 million, with the same rows. Roadmap item 1226 covers the scan of the closed
relation that a later run of a session still makes.

A demand session now sorts each chunk of derived facts it exports in predicate, object and
subject order, the order in which joins mostly derive them, because a query that reads a
cached table inserts its facts into the query's overlay and the operators' own order made
that slower. A session checks its rules for operators at its first run, so a session served
from the cache skips the check, and `Closures::detect` passes over adorned copies that
cannot be transitive before taking them apart. On forge the reasoning latency gate then
found no metric slower than before the operators in every round, where the first gate had
found `owl-rl` demand-cached `q11` slower in every round.

### Targeted checks on a remote host

`mise run check:remote --host <host> '<command>'` runs one command, such as `mbx check` or
`mbx nextest run -p <crate> --test <name>`, on an ssh build host or a Boat worker in a full
copy of the working tree, with the pinned compiler and mbx, and prints its log and exits
with its code. It is `scripts/remote-ci.sh --cmd`, so it waits for the host's heavy lock and
keeps the host's disk floor.

### A free-disk floor on ssh build hosts

`scripts/remote-ci.sh` and the batch gate now refuse an ssh host whose disk is below the
floor, as they refused a Boat worker, which completes roadmap item 1130. Under the host's
heavy lock a lane CI job needs 85 GiB free and a gate part 110 GiB, and an ssh host that is
short first runs `mbx gc` with `gc.min_free_size` raised to the floor. On an ssh host a lane
CI job also watches the free space while its build and tests run and stops with exit 5
when less than 4 GiB is left, so the server's tests no longer fail against their 1 GiB
reserve when another job fills the disk, and its temporary files live beside its worktree. The
gate driver's own check only reads and warns. The gate's
default disk needs rise from 30 GiB for a ci half and 15 GiB for a conformance half to the
110 GiB floor of a cold build, and `gate.sh --hosts` shows each host against the floors.

### Browser tests on a local debug build

`mise run ui:e2e` now builds the formatter's WebAssembly module before the UI, as
`ui:e2e:mock` does. The tests of the Pattern pane, the plan's pattern and **Apply to
query** in the facets of a query need the module, and they now pass against a local debug
server. Before the servers start, the setup looks for the module in the directory that
`SPARKLES_UI_DIR` names, or else in `ui/build` for the default debug binary, and stops with
a message when it is missing. `SPARKLES_E2E_NO_WASM=1` skips that check. The lens tests now look for unlabelled nodes under the full IRIs that the rendering
preferences draw. The outbound-policy test of ontology imports asks for a link-local
address, which the test server's policy refuses before it connects, although it allows
private addresses. This completes roadmap item 1131.

### Registered property functions under RDFS on read and reasoning

A query could abort the server process when RDFS on read was on and the schema declared
a registered property function a subproperty of a predicate the query named. The
rewrite added a call that the query had not been prepared for, the call panicked, and
the stream's destructor panicked again while unwinding. A schema that gave the function
a domain or range, or put a subproperty below it, could also add or change a call, and
the seed queries of query-time reasoning ran a written call in the same unprepared way.
The RDFS rewrite now derives nothing through a registered property. It keeps the
query's own call and its list arguments as written, after the patterns that bind its
inputs, and adds none, and a reasoning seed set that would need a call is derived from
constants instead. RDFS on read had also refused a written call with a list argument,
or one whose input came from a rewritten pattern, and both now run. A callback reached from an unprepared
query now fails that query with an error, and the stream and accumulator destructors no
longer panic. This completes roadmap item 1198.

### DISTINCT on charged buffers

A cursor DISTINCT keeps its set in `Charged` buffers, which take their memory charge from
their own allocations at one growth site, so the set is admitted to the query's budget
before it grows, which completes roadmap item 1183. A shared heap audit compares every
cursor operator's heap with its ledger, and the operators it finds above their ledger
have roadmap items of their own. Seven DISTINCT sweeps over a range of budgets fit every
budget they fitted before the move with the same answers, and three of them now fit from
smaller budgets, such as 40,960 bytes in place of 57,344 for a one-column spilled set. On
forge at 1.05M quads, streamed DISTINCT of two columns of a join takes 1.008 times as long
as before and a wider one 1.033 times, which roadmap item 1237 recovers, and the other
DISTINCT queries take the same time or up to 3.5% less.

### Streamed answers through the engine buffer

The cursor writers of streamed SELECT, native JSON, RDF and Jena graph answers write
through the engine's 8 KiB buffer, as eager answers do, which completes roadmap item 240.
A streamed request on the large answers of the synthetic benchmark at 1.05M triples runs
0.46 to 0.69 times the instructions it ran before, and on atlas with 12 threads it takes 0.42 to 0.77 times its former wall time, which puts it ahead of the eager request on those answers. The access log and the metrics report
the rows whose bytes the response writer accepted for a streamed body that stopped
partway, as they do for an eager one. A streamed body
that the result-size budget stops after its first bytes now sends what it had buffered
before it aborts the transfer, as an eager body did, so a client receives up to one more
chunk of complete rows before the abort.

### The UI's result table under automatic execution

The query page's result table now runs a query in the server's default execution mode
instead of asking for eager execution, so plans that are faster as cursors, such as plain
scans of a thousand rows or more and large groupings, stream there too. When a streamed answer reaches the row limit, the Table tab
reads the count with a plus sign, such as `1,000+`, and a notice says that there may be
more rows and that the total is unknown. A streamed graph answer, whose statements arrive
as quads, draws as an eager one does. A comparison on the history slider still reads both
states eagerly. A streamed answer skips the full-result cache, so rerunning it is not
served from the cache. This is part of roadmap item 7.

### Instruction counts per request before timing

`mise run bench:request-insn` counts the user-space instructions, cycles and CPU time per
request of two server builds, query by query, in rounds of A,B,B,A on one pinned core,
and reports each query's ratio with a 95% interval and the spread over processes. Lanes
now count before they book an Intel host. An A-against-A run on `stanley` set the noise
floor at 1% for queries under 2 million instructions per request and 0.25% above. Back
tests showed that the counts flag item 678's slower string floors, at +13% and +29%
against +25% and +33% in time, and miss item 1039's per-block charge, which added
execution time without adding instructions. Counts measure the whole request,
so they cannot resolve the 0.5 µs bound of the Intel rule on queries under 0.3 ms, which
are still timed, as are changes to charging, allocation, atomics, locks, thread
hand-offs, system calls, the response path, layout and concurrency. Instructions do not
bound cycles either, so a change cleared by its counts leaves any cost in cycles alone to
the batch screen and the forge checks after the push.

### Materialized inferences under the clause keywords of entity frames

The read-only materialized region of a property or individual frame in Browse and the
ontology editor groups its rows under the frame's clause keywords, such as Types, Facts and
SubPropertyOf, in Manchester syntax with an Inferred badge on each row, in place of a list
of functional-style axioms. The rows stay in their own region below the asserted frame. Names link to their pages in Browse and select the entity in
the editor, and their labels come from the same pinned read as the rows. Entailments that
every entity of the profile has, such as a property's subproperty relation to itself or a
type of `owl:Thing` or `rdfs:Resource`, are counted instead of listed. This is part of
roadmap item 622. Classifier-backed inferred axioms beyond named-class parents and
equivalents, and explanation links from F24's justifications, remain open.

### Aggregate errors follow Jena by default

MIN and MAX are now unbound when one of their arguments is an error, such as a value
that OPTIONAL leaves unbound, as in Apache Jena, and `GROUP_CONCAT(DISTINCT …)` over no
rows is unbound as Jena makes it. Earlier releases let MIN and MAX pass over such
arguments, so queries that relied on that answer differently. The setting
`aggregate-errors` chooses among three readings, `jena` (the default), `sparkles` (the
earlier answers) and `spec` (the text of SPARQL 1.1 and 1.2, in which MIN is unbound, MAX
passes over errors, AVG over only errors is `0` and GROUP_CONCAT takes only strings),
which completes roadmap item 1064. A query sets it with the `aggregate-errors` request
parameter, the library's `QueryOptions::aggregate_errors`, the Python, Node.js and JVM
query options, the MCP argument `aggregateErrors` or `--aggregate-errors`. A dataset keeps
its own at `/$/aggregate-errors/{ds}` in `aggregate-errors.json`, and `sparkles serve
--aggregate-errors` and the NixOS option `aggregateErrors` set the server's default.
Materialized views and live queries follow the dataset's reading and evaluate again when
it changes, and a query under another reading evaluates a view's query from the data.
The incremental group state now keeps error counts, so view checkpoints of earlier
releases are refused and rebuilt from the data on the first start, and a deployment with
views should expect that rebuild. The memory tools, GraphRAG's fact reader and the UI's
agent and nearby lists ask for the `sparkles` reading, since they want the values
present. Backups now hold `aggregate-errors.json` and `describe.json`, which earlier
backups left out, so a restore kept the data but lost a dataset's DESCRIBE setting.

### Eager aggregates over IRI comparisons and EXISTS

An eager aggregate whose argument compares a variable with a constant IRI or holds an
EXISTS, such as `SUM(IF(?p = ex:nobody, 1, 0))`, no longer decodes that variable's terms
before it runs. The grouping operator of item 826 evaluates such arguments as BIND does,
and that path decoded every vocabulary column an expression named once the table passed
16,384 rows, although these columns are answered from term ids. The decode now covers
only the columns whose values the expression reads, which also spares eager BIND and
ORDER BY keys of the same shape. On forge with one thread over 1,000,000 people, the query
takes 15.1 ms against 60.1 ms on the previous main and 16.1 ms before item 826, and its BIND
form 15.2 ms against 60.9 ms. Its EXISTS form takes 867 ms against 918 ms, since the EXISTS
evaluation itself sets most of its time. Arguments that read values, such as
`STRLEN(?name)`, still decode their columns first, since that was faster on one thread
than reading them row by row. This is roadmap item 1098.

### Rule programs with relations and negation

A reasoner rule text can declare relations with `.decl name(col, …)`, write relation atoms
in rule bodies and heads, negate a triple pattern or a relation atom with `not`, and write
forward rules as `head :- body.` clauses, the rule-file subset of the Datalog syntax of
spec C24 §6.2. Such a text is one stratified program, which materialization, incremental
maintenance, witnesses, explanations, query-time reasoning and why-not answers all read,
and relation facts never reach the dataset. A program with `not` runs in full on every
update, and one with an existential head or an include of the OWL rule sets is refused. A text without the new syntax is
parsed and evaluated as before. `Clause` gains the `Relation` and `Not` variants and
`Rule` the `include` field, `parser::rules_text` writes a parsed program back as text, and
the web UI shows a relation fact in an explanation as `name(args)` and leaves it out of
**Show on graph**. The `owl-rl` profile keeps its property chain and key rules per length
until roadmap item 1102 lets a query-time demand bind a later column of a relation.

### One load plan

`LoadPlan::choose` in `store/load_plan.rs` now picks the bulk path or a transaction for
`Store::load_with`, `Store::replace_with`, `WriteTxn::insert_bulk` and RDF Patch, which
each had a rule of their own, and a table test records the plan of each entry point at
the boundaries. The threshold test is strict everywhere, so a batch or a patch of exactly
the bulk threshold now commits in a transaction. A load into an empty store still takes
the bulk path unless all its inputs are streams that end within 8 MiB, and a graph
replacement still takes a transaction unless its estimate or its streams are above the
threshold, whatever the store holds. A stream load into a store that holds data reads its
stream ahead up to 80 bytes per threshold quad, as a replacement did, and takes the bulk
path past that bound. A bulk replacement returns the quads it parsed, duplicates
included, as the transactional path and the documentation already did, where it used to
return the quads the store held afterwards. Every stream of a load or a replacement now
checks the write's deadline and cancellation beneath its decoder whichever plan runs,
which a load into a store with data and a write limited to some graphs did not do before.
A write limited to some graphs still parses its sources in a transaction, and a bulk
insert or a patch under such a limit, whose graphs are checked as it is staged, may still
take the bulk path. A dry run of a load or a replacement through a transaction is no
longer refused by an in-memory dataset's memory limit while its sources are parsed. It
returns a preview that reports the refusal the write itself gets, as a dry run on the
bulk path does, with the sizes of the check that refused it. The refusal comes before a
rejection by the guard, and for a replacement before a failed precondition too, since the
write meets them in that order. This corrects the dry run of a large first PUT into an empty in-memory
dataset and of a large POST into one with data. Durability, the write-ahead log and the
on-disk formats are unchanged.

### Dependency security updates

The Office converter reads ZIP containers with zip 9.6.1 instead of 7.4.0, which fixes
GHSA-m665-v7pm-7grj and the four other zip advisories for `sparkles-office` and its fuzz
target. zip 9 refuses to inflate an entry past the size its header declares, so a part
whose header understates its size now fails as `conversion-failed` with status 422,
where a deflate bomb of that kind used to reach the part limit and fail as `too-large`
with status 413. Local embeddings run on Candle 0.11.1 instead of 0.9.2, which completes
roadmap item 1048. It requires zip 9 and the pure-Rust tokenizers 0.23 that
`sparkles-embed` already used, so the root `Cargo.lock` holds only zip 9.6.1 and the build
gains no C or C++ code. Candle 0.11 runs large elementwise operations on a process-wide
thread pool of its own and, without a thread setting, reads `/proc/cpuinfo` for every
matrix product on machines whose kernel reports the same capacity for every CPU. The server
therefore sets `CANDLE_NUM_THREADS=1` and `CANDLE_CPU_MASK` at startup unless the
operator set them, which keeps Candle's work on the embedding pool's threads at their
lower priority. The vectors of all-MiniLM-L6-v2, nomic-embed-text-v1.5 and
Qwen3-Embedding-0.6B match 0.9.2's within 3.5e-6 per component. On a 20-thread Intel
host, all-MiniLM-L6-v2 embeds documents 21% faster, and the other models' document
throughput and query latency stay within 3%. The web UI builds
with vite 8.3.3, vitest 5.0.3, adapter-static 3.0.11 and SvelteKit 2.70.4, which fix
their advisories. The SvelteKit advisories that only 3.x fixes concern features the
static UI does not use, and roadmap item 1049 covers the migration.

### String comparisons through a per-query floor cache

`FILTER(?x < ?y)` and the other order comparisons of two columns of stored strings read
the strings' order from their vocabulary ids and floors in streaming execution as well as
in eager execution, which completes roadmap items 678 and 1069. The floors live in a cache
that lasts the query, charged to its memory budget inside the spill threshold and capped
at 64 MiB or a sixteenth of the budget, so a cursor's batches share them. On forge at 1.05M
triples with one thread, streaming `str-pair-names` takes 0.517 of its earlier time and
`str-pair-lt` 0.815, while `str-pair-colleague`, whose names rarely repeat, takes 1.042,
and 1.065 with 12 threads, which item 1088 follows. Every worker of a comparison reads and
writes the slots of one table of floors without a lock, which replaced an earlier map per worker that
computed a repeated string's floor once per worker.

### Fewer rooted classification runs past their bound

With `Limits::rooted`, an existential restriction into a singleton, or into a class below
one through told subsumers, names its individual in place of an anonymous successor, which
is a fifth recorded departure of the rooted run (roadmap item 822). It removes the
rewriting of every clause over the successor by its equality to the individual, so
shoi-005, 027 and 032 of the nominal fixtures now finish within the bound with HermiT's
taxonomy, 48 of the 50 in all, and the fixtures that finished before derive about half as
many conclusions at the median. On 393 generated ontologies with keys or the universal
property, 339 rooted runs finish within the bound where 274 did. A run that counts keeps
the successors. The context of `owl:Thing` is now a query context of the rooted run, so
an axiom that makes every element one individual gives the subsumptions of `owl:Thing`
it entails, which completes roadmap item 1070. shoi-022 and 042 still pass the bound.
shoi-022 joins the duplication of ground reasoning across contexts in roadmap item 1061,
and roadmap item 1075 follows the disjunctive equalities of constants in shoi-042, so item
822 is complete. The taxonomy no longer panics when an incomplete run derives two classes
equivalent and only one of them equivalent to `owl:Thing` or unsatisfiable, and places
both where the equivalence puts them.

### Root scans read a shared block in place

A cursor scan that shares its block with the batches it hands out keeps no weak handle on
the block and reads it in place, and it takes the block back from the shared batch only
when it switches to owned rows inside the block or a batch declines the shared path. This removes most of the cost that the
uncharged scan of item 1039 added. On 100,000 people on atlas with one thread, `root-scan`,
`export-500k` and `root-limit` are 1.6% to 3.5% faster in server time. Against the build
before item 1039, `root-scan` still takes 2.4% longer under streaming and 1.1% under
automatic execution, about 2 and 1 µs, and roadmap item 1063 stays open for that remainder.

### Keys and the universal property in rooted classification runs

With `Limits::rooted`, the disjunctive rules take keys over object properties and the
universal object property, which completes roadmap item 805. A key becomes class axioms
that mark the values of each named individual and make two named instances that share a
named value for every key property equal, and the universal property becomes a symmetric
transitive property that links every element to a fresh hub individual. The fresh names
never reach an answer, and an ontology that names an entity with their prefix, a key
whose rewriting passes its budget or a cardinality of the universal property keeps the
default answer. On 392 generated ontologies, no rooted run reports a subsumption HermiT
does not, and ore_ont_14924, which passes the run's bound, is item 1061.

### Cursor scans charge no index block

A cursor scan over an immutable snapshot keeps its place inside an index block between
batches through a handle that leaves the decoded columns to the block cache, and it
decodes the block again when the cache has dropped it. It no longer charges a whole
block's columns, about 1 MiB, from its first read, which completes roadmap item 1039.
That charge was taken only when the budget had room for it, so a query such as a count
over a path closure could be refused under a budget above one at which it answered.
Batches that a cursor root hands out without copying share one charge of their block's
decoded columns, which lasts while the root scan reads the block or any of the batches
is held. The root shares a block only when the budget
leaves room for a whole block's columns, as before, and copies rows otherwise. The eager
memory retry no longer counts a block in its test of whether a cursor fits, so automatic
execution answers some queries under small budgets that it refused before. The decoding
of a large term beside a shared batch can still be refused under a budget at which a
copy would answer, which roadmap item 1051 holds. A cursor that reads a snapshot without filling the block cache, as an
export does, decodes its current block again for each batch of copied rows.

### Reference evaluator for the differential tests

A test-only evaluator in `crates/sparkles-core/tests/support/reference` follows the
SPARQL 1.1 and 1.2 algebra literally and shares only the parser with the engine, which
completes roadmap item 512. It answers all 508 SPARQL 1.0 and 1.1 and all 63 SPARQL 1.2
query evaluation tests under an exact comparison. It is the oracle of the seeded cursor
differential in place of the eager executor, and the optimizer, index-join and
string-filter tests compare the engine with it as well as with `Optimizations::NONE`. It
notes the values and rows that the specification leaves open and the sort key of each
row, and one comparison in `check.rs` passes no answer that the specification forbids
and reports a partial, unordered or skipped comparison where it cannot decide. Where Jena's reading differs from the specification's
text and the engine follows Jena, as for the default graph of several FROM clauses, the
evaluator follows Jena, and the W3C suites run under the text. It found four groups of
engine disagreements. MIN and MAX pass over errors, AVG over errors only is an error and
GROUP_CONCAT reads IRIs and numbers, roadmap item 1064, integers and decimals beyond the
engine's decimal range are not numbers, roadmap item 1065, the string functions ignore the
base direction of their arguments, roadmap item 1071, and three XSD and XPath readings
differ, roadmap item 1077.

### EXISTS inside larger expressions

Both executors answer an EXISTS inside a larger expression, such as IF, OR, an aggregate
argument or an ORDER BY key, from the key set of its pattern, as they answer a FILTER
EXISTS, and automatic execution streams such plans. On an Intel host at 10.5M quads with
one Rayon thread, a SUM over IF(EXISTS …) went from 885 to 16 ms eagerly and from 913 to
15 ms streamed. Every row is probed, also one on which the expression does not reach the
EXISTS, so an IF branch that is never taken still builds the key set, which roadmap item
1080 covers. An EXISTS pattern evaluated per key now streams too, and the plans that stay
eager are an EXISTS over a SERVICE, an EXISTS nested more than four levels deep, which item
1081 covers, and an OPTIONAL whose condition holds an EXISTS, which item 570 covers.

### Conditional merge OPTIONAL in the cursor

The cursor merges an OPTIONAL with a condition over two inputs sorted on their shared
variable, as eager execution does, and tests the condition on each batch's pairs. Both
plans name the merge, and `merge_left_join` selects it in both modes. On an Intel host
at 10.5M quads with one Rayon thread, the streamed `optional-filter` went from 46.6 to
19.3 ms and `optional-cond` from 70.1 to 19.4 ms. At about 2.5 pairs per left row the cursor still takes 1.18 to 1.36 times
the eager time, so an OPTIONAL whose condition holds an EXISTS stays eager under
automatic execution, which item 570 keeps open. Item 1105 gives a future admission the
build's merge order, and items 1106, 1137, 1143, 1144 and 1145 follow the EXISTS
counters of the cursor's plan, the charge of the merge's variable map, a 0.9% cost of a
hashed control, the reservation of a spooled frame and the eager memory retry.

### MCP tool profiles and semantic search

`sparkles mcp --profile` and `--tools`, and `serve --mcp-profile` and `--mcp-tools`,
offer only the tools of the `explore`, `memory` or `admin` profile or the named tools,
which completes roadmap item 489. An unknown profile or tool is refused with the valid
names, a profile never lifts the write switches or the caller's grants, and the
`initialize` result reports the active set as the experimental capability
`io.sparkles/toolSet`. The new MCP tool `search_semantic` embeds the query text with the
provider of the dataset's vector index and fuses its nearest entities with the full-text
ranking by reciprocal rank, as `spk:hybridSearch` does, which completes roadmap item 490. It refuses with
`no-embedder` when no index embeds query text and reports a provider failure as
`embedding-failed`.

### Jena hybrid rules

`@hybrid jena .` in a rule text compiles a forward rule's nested backward rule
`B1 -> [H <- B2]` into the query-time rule `H <- B1, B2` and leaves it out of the
materialization, as Jena's hybrid engine runs it on demand, which completes roadmap item
19's Phase 2. A rule that the split cannot state as Jena runs it is refused, such as one
with a functor term, a builtin that has a side effect or makes terms, or `noValue`. The Fuseki converter writes the directive for a GenericRuleReasoner in
the hybrid mode. On a rules file checked against Apache Jena 6.2.0, the materialization
equals Jena's forward deductions and the query-time answers equal Jena's.

### OWL 2 QL rewriting

The `owl-ql` query-time profile rewrites a query against the OWL 2 QL axioms of the
input graphs with PerfectRef, as part of roadmap item 19. Each basic graph pattern
becomes a union of patterns over the stored facts that streams, distinguished variables
are never bound to unnamed individuals, and `budget.maxUnion` bounds the branches, past
which the `owl-rl` demand program answers with a warning. The setting's `GET` lists the
axioms outside the profile, a materialization refuses the profile, and the UI offers
it. The answers of the 14 LUBM queries equal an OWL 2 RL closure of LUBM's OWL 2 QL
fragment, row for row. A rewritten pattern keeps SPARQL's bag semantics, so a variable
that stored facts bind keeps its values whether or not the query projects it.

### Query-time reasoning in the UI

The query page's **Options** menu chooses the reasoning of a query as part of roadmap item
19. Its selector sends `reasoning` as the dataset default, off, materialized, demand or
auto, with a profile for the last two, and a result that derived facts shows what
`Sparkles-Reasoning` reports. The server exposes that header to cross-origin pages.

### SHACL rules

Roadmap item 838 adds the `shacl-af` reasoning profile, which materializes SHACL Advanced
Features rules read from a shapes graph. Triple rules evaluate the 2017 node expressions,
including calls of `sh:SPARQLFunction`s, and SPARQL rules run their CONSTRUCT queries per
focus node with `$this` pre-bound. Conditions, deactivation and `sh:order` groups are
honoured. A group iterates to a fixed point, or runs once with `mode=one-pass`, and a
group past its round cap fails the run with an error that names its order. SPIN rules
with `sp:text` run as SPARQL rules. The Fuseki converter maps a reasoner with
`ja:reasonerURL sh:Rules` to the profile. TopBraid's rule tests pass. Updates of such a
materialization run in full until item 958, and SPIN rules in RDF syntax alone are item
959.

### Bindings

Calls that read a few quads cost less, as part of roadmap item 33. Pattern reads remember the base
vocabulary's answers for the terms a thread asked for last, which nearly halves a Python
`in` and takes 30% off a JVM `Graph.contains`, for about 115 KiB per thread
that reads patterns. A result cache key that is all ASCII renames generated variables
without a regular expression, which takes a quarter off a short property path query
through Python. A streamed Node SELECT decodes each distinct term once per batch of the
query and writes its text once per batch it sends, which takes the export of 105,302
rows from 105 to 40 ms. A Python cursor decodes up to 255 further rows ahead in one
detached call, held outside the query's memory budget until they are read, which takes
a row on the main thread from 2.75 to 1.61 µs. The async cursor reads its plan when
asked and on close. The figures are from atlas at 105,302 triples.

Each binding answers many membership tests in one call. `Dataset.contains_all` in
Python, `DatasetGraphSparkles.containsAll` on the JVM and `Dataset.hasAll` in Node take
a batch of quads and return the answer of `in`, `contains` or `has` for each, in order
and from one state of the dataset. On atlas at 105,302 triples, a probe in a batch
of 64 took 0.31 µs on the JVM against 0.97 µs for a single call, and 0.31 µs in
Node against 0.84 µs. In Python a batch saves about a tenth, since the lookup is most
of an `in`.

### BIND reuse across cursor batches

A cursor BIND keeps observing repetition after its first batch, through a sampled sketch
of its input keys and the exact distinct count of each batch, and admits its map of
results when one row in eight repeats, or half the rows of a parallel-capable expression's
first batch on more than one worker. Before, a first batch without enough repetition
ended reuse for the query, so an input whose keys repeated only after 65,536 rows
evaluated every row. A map that stops paying is released, and the sketch and the map are
charged to the query's memory budget, about 128 KiB and 6 MiB when full. A refused batch
charge releases them and evaluates the batch the ordinary way. A refusal of memory that
the evaluation of the map's misses meets beside the map, including the terms it interns on
the way to its result, releases them too. The misses that finished keep their values and
are not evaluated again, and the remaining keys are evaluated the ordinary way in row
order. A finished miss's transient allocation, such as the decode of a long triple term,
is therefore not met a second time after later rows' results are retained. A miss that had
not finished is evaluated again, and on several workers a later miss can finish while an
earlier one is refused, so the earlier row's work repeats beside the later result. Item
1322 tracks the case where such a retried row repeats a large transient allocation beside
an intermediate term that it had already interned. After such a refusal the miss gives up as it would after
a query's memory failure, so it evaluates no `COALESCE`, `IF` or other arm that the
ordinary evaluation skips. A BIND that ends its input releases
them for the operators above it. Expressions that can construct a geometry never enter
the map, because each geometry they build stays charged until the query ends. On more than one
worker, weak repetition of a parallel-capable expression admits the map only when the
measured evaluation rate says it pays. The map's misses and the ordinary evaluation share
one split controller, which keeps a contended expression serial for a cooldown and then
retries the pool, in place of disabling parallel evaluation for the rest of the query.
Roadmap item 293 stays open for its confirmation on forge, items 1082, 1083 and 1319
follow the remaining costs, and item 1320 follows the charges that stand above the map's
heap.

### One plan in every execution mode

A query has one plan whatever its execution mode (roadmap item 827), and EXPLAIN shows
it. `spk:hasPredicate` reads the predicate patterns a block of subjects at a time in
every mode, and a spilling DISTINCT over an ORDER BY deduplicates below the sort in every
mode. Every ASK and every LIMIT without ORDER BY pulls its input through cursor operators
that stop at the rows it needs, in eager and automatic execution as in streaming, so a
filter or a join under a LIMIT reads its input once rather than in growing prefixes. The
planner runs a small input whole instead, when exact index counts bound each of its
operators to a cursor batch, it evaluates no expression and its estimated cost past the
first rows is below the cost of building cursor operators, and an EXISTS pattern
evaluated per row does the same. A whole run that a row or memory budget refuses pulls
the input instead. An ASK or a `LIMIT 1` over a keyed join reads both inputs alternately
and keys each row once. A cursor FILTER without effects reads larger batches while its
rows do not pass. A LIMIT of no rows over a pattern scan reads no pattern. A UNION under
a LIMIT or an ASK reads its cheapest branch first in every mode. Automatic execution
streams every ASK without initial bindings whose input does not run whole. A pattern
scan's reader charges the patterns it decodes as they grow, and the decoded rows of a
pulled result charge their terms in steps. A pulled limit takes the query's memory
ledger, which a small eager LIMIT over anything but a scan or a table of values did not
take before. A cursor cross product holds its smaller input and streams the larger one. A
LIMIT over an inner hash join builds the index of one whole input, which takes more
memory than the eager limited join it replaces when both inputs are large, and roadmap
item 947 follows it up. Some pulled first rows still take 1.05 to 1.37 times as long as
the eager path did, and roadmap item 952 follows them up.

The WHERE clause of a SPARQL Update, the queries of SHACL-SPARQL constraints, SPARQL
functions and node expressions, and the correlated EXISTS conditions of incremental views
pull their ASK, LIMIT and EXISTS patterns the same way (roadmap item 980). Their contexts were not shared with the cursor operators, so they
read the whole input of such a pattern. An update whose WHERE clause takes one row of a
product of two 1,000-row patterns produced two million rows and now produces about a
thousand, so it fits a budget of produced rows again, and a view whose EXISTS pattern
is such a product builds within a 4 MiB budget instead of asking for 40 MB. These contexts now charge their
retained state, such as the EXISTS memo, to the query's memory budget, as a query does.

### Valid time

C27 Phase 1 is complete (roadmap item 341). An authenticated claim proposal records each
new source revision's first availability as the server time of the commit that
publishes it, and an as-known read with `at=time:` excludes revisions imported after
its cutoff whatever their publication dates. Attempts to backdate availability through
the proposal body, SPARQL Update, the Graph Store, RDF Patch or a load are refused
before anything is written. A clone's root commit is no longer earlier than the commit
it copies when the server clock runs behind.

A claim proposal can carry the claim's validity record through `validity` on
`POST /{ds}/claims`, the MCP tool `propose_claims` and `sparkles::evidence::propose`
(roadmap item 925). The server stores it with the claim and refuses intervals that the
valid-time shapes refuse, and claim scope no longer accepts valid-time predicates.
Claims without validity keep their record and payload digests. `ClaimInput` has a new
`validity` field, so Rust code that builds it field by field adds `validity: None`.

### Format

A generation with binary characteristic sets requires dataset reader 17 before
publication. Formats 5 and 6 use version 1 of `stats.bin`. Older generations with
inline sets remain readable. Backups and clones preserve the required file.

The opt-in segment tier raises the dataset reader floor to 16 before
evicting immutable Format 6 permutation data. Each cold range keeps a
version 1 `tier-receipt` beside its local metadata. The private segment cache
uses a version 1 `cache.json` marker bound to the backend UUID. SPO remains
local. Backups and clones materialize the data without tier credentials.

The index reader accepts Formats 5 and 6. Full builds still write Format 5 by
default. The opt-in Format 6 writer partitions the vocabulary and permutation
files and records their lengths and SHA-256 digests in the generation manifest.
Format 6 compaction raises the dataset reader floor to 15. A partial build
leaves occupied vocabulary labels in place and hard-links unchanged partitions
and permutation ranges. A full build assigns new labels when a gap fills.
Readers share immutable mappings across branches and generations. Vocabulary
and segment directories stay mapped while their readers live. Permutation
data map on demand, with up to 64 warm data mappings across the process.
A reader that outlives its generation pins the remaining data mappings before
collection. A mapping budget refusal can delay collection.

New vocabularies write `vocab.idx` version 2 with a SHA-256 digest of its
entries. The generation declares the required `vocab-idx-digest` feature.
Version 1 remains readable. Both versions must match each indexed block's
offset and first key at open.

A combined guard writes the ordered guard list and both inline sources in
`validation.json` format 4. A standalone ShEx guard with a graph and file schema also
writes format 4. Standalone formats 1 through 3 remain readable.

The first-release format cutoff of item 479 implements X16 Phase 1. `dataset.json` is written
as `format` 2 with `minimumReader` 5 or more, and a `format` 1 file or one that requires a
reader below 5 is refused with the dump-and-reload message. The generation index is
written and read as format 5, which is format 4 with the `features` list always present
and `vocab.idx` required, and formats 2 to 4 are refused. The write-ahead log reads
versions 1 and 2 and refuses a headerless log, version 0. The delta vocabulary reads the
framed version 2 and refuses the pre-release file of the entries alone, and the
`sparkles migrate` step that rewrote it is gone, so no step is registered. Backup key
slots read format 2 alone. `sparkles vocab-index` no longer writes `vocab.idx`, which
every generation has, and still adds the numeric column. The legacy framing of the
write-ahead log, which told a pre-release commit record from a torn one through
`walStrictFrom` in `commit.json`, is gone with the headerless reader, `sparkles check`
reports every log and index form that open refuses, and the open syncs a generation's
directory after it creates the log, so a crash after the first commits of a new log
cannot lose it. The two pre-release fixtures stay in `testsuite/formats/` for their
refusal tests, and a fixture written at the cutoff commit joins them.

The control keyspace of item 933 adds `control.bin`, a checkpoint of the control state at
version 1 that is replaced atomically, `control.log`, a log of control-only frames at
version 1, and version 3 of the write-ahead log, which carries control records inside a
transaction and is written by every store whose keyspace is enabled. Each file is listed
in the format registry, and a reader refuses a version it does not know before it reads
further. A version 3 log needs dataset reader 9, a `control.log` without `control.bin` is
an integrity error, and a backup that holds `control.bin` or `jobs.json` requires the
backup feature `control/1`. `sparkles check` has a `control` check of the two logs'
ordering.

### OWL classification

The Horn classifier skips R7 predecessor searches when the trigger cannot
contribute a pair and checks the run's bounds during growing scans. It also
omits a link covered by a retained subrole link to the same successor and a
repeated core at the successor itself. Four assertion-heavy ORE 2015 DL files
classify 9 to 12% faster on one thread and 18 to 23% faster on four by the
median of paired Atlas rounds, with unchanged taxonomies.

A property assertion `r(a, b)` over a property with a range links `a` to `b`'s own
context, and the index tells `b` the range. Before, the index made a context of `b` with
the range for each such assertion, which derived `b` and repeated what `b` holds, under
the EL rules and the Horn rules alike. On `atlas` the four ORE 2015 DL files with 7,856 to
114,957 property assertions classify in 0.60 to 0.63 times the time on one thread and
0.72 to 0.92 times on four, `ore_ont_4510` in 240 instead of 401 ms on one thread, and
`ore_ont_9654` in 3.1 instead of 5.4 s. The EL rules alone take 0.65 to 0.71 times the
time on the four files on one thread, and the Horn rules take 1.8 to 2.0 times the EL
rules' time, which roadmap item 1025 still follows. At a context with several at-most
restrictions the Horn rules merge the successors of one restriction in a flush, so the
conclusions that wait in an activation are bounded by the state the run has charged
(item 1026). The taxonomies of GO, ChEBI lite, the 298 ORE 2015 EL files and the DL
development set are unchanged. GO classifies 2.3% slower on one thread on `atlas` with
the same conclusions, and `ore_ont_1370`, `ore_ont_16744` and ChEBI lite 0.9 to 1.6%
slower, which item 1028 follows. Timed against the build before item 869 now that item
990 bounds its disjunctive attempt, `ore_ont_9663` classifies in a median of 8.75 against
8.17 s on four threads, which item 1027 follows. A prototype that tells a successor once
that it has an instance took 1.4 to 1.9% off the four files and is recorded as an
experiment that was not kept.

With the Horn rules, a universal restriction or an at-most restriction at a context that
has an instance sends an individual among the context's successors what the successor
must hold. Before, the rules made a context for the conjunction of the individual and
the fillers, which derived the individual's subsumers again. On
`atlas` four ORE 2015 DL files with 7,856 to 114,957 property assertions classify in 0.38
to 0.49 times the time on one thread and 0.47 to 0.62 times on four, `ore_ont_4510` in 406
instead of 945 ms on one thread. Their taxonomies and those of GO, ChEBI lite, the 298 ORE
2015 EL files and the DL development set are unchanged. The Horn normalization passes
over assertions about anonymous individuals, which the reader leaves out, and the index
stage of four files with 243,972 to 457,662 of them takes 136 to 251 ms less. The Horn
rules still take about twice the EL rules' time on the four files, which item 1025
follows, and item 1026 follows the links that an at-most restriction gives a context
before a bound counts them. This is roadmap item 869. Item 868 asked for a cheaper
criterion for the witnesses of a Horn run with individuals. A scan of the development set
measured the witnesses and the time of their worlds, which is at most 17.4 ms on a file,
so the criterion is not built and the item is closed.

A run of the Horn rules without individuals passes over a successor whose role and core
another successor's contain, and sends a predecessor each successor's core once (roadmap
item 710). A generated ontology of 15 axioms that derived 210 million conclusions in 5.1 s
on one thread on `atlas` derives 2.0 million in 69 ms. A product of the disjunctive rules
that is not ground forms its unions list after list and keeps only the least unions of each
step of up to 4,096 unions (item 969), which takes three classifications of `ore_ont_14817` of ORE 2015 on four threads on
`atlas` from 59.7 to 79.5 s down to 19.9 to 38.9 s. Three more counting fixtures finish
within the counting bound.
A run of the Horn rules reduces each automaton before it unfolds a universal or a negative
existential restriction by it (roadmap item 693). It merges the states that accept the same
words by the same transitions, drops a transition that another covers by a superproperty,
and drops the transitions by properties that no link of the run can have. On one thread and
without their disjunctive attempt, the Horn rules derive 22.1 million conclusions on
`ore_ont_14817` where they derived 29.1 million and 35.6 million on `ore_ont_9663` where
they derived 50.9 million, with the same taxonomies. On the benchmark host the Horn rules
without that attempt take 0.80 and 0.75 times the time of the build before on one thread,
and `ore_ont_9654` classifies in 0.25 times the time.
A run of the disjunctive rules without counting or the rooted rules ends once it has
derived 384 conclusions for each class of the signature, and at least 2,097,152, and the
Horn rules answer as they do past its memory budget (roadmap item 990).
`Limits::dl_attempt_work` sets the bound and `Stats::dl_attempt_over` reports it. On four
threads on `atlas` the bound takes `ore_ont_3215` from 110 to 138 s down to 4.4 to 4.6 s,
`ore_ont_14817` from 10.1 to 30.3 s to 7.9 to 11.3 s and `ore_ont_9663` from 12.3 to
20.6 s to 7.5 to 8.8 s.
The attempts that finish on the ORE 2015 DL development set stay far within the bound
and give the same taxonomies, and three of them, `ore_ont_10140`, `ore_ont_6952` and
`ore_ont_11460`, classify 1.06 to 1.15 times slower in the EL part of their saturation,
which item 1012 follows. A run that keeps the contexts of the last one counts the
conclusions of the runs since the last full run and starts again in full past the bound.
That sum approximates the count of a run that starts again, so after some edits a kept
run can answer in full where a fresh run would take the Horn rules' answer, which item
1010 follows.
The sort of successors charges its memory in batches and passes over most pairs by a
signature of their cores, and files that it does not prune classify up to 6% slower, as
`ore_ont_9855` does on four threads, which item 991 follows.

A classification after an edit of class axioms keeps the contexts of a run with the Horn
rules without individuals and of a run of the disjunctive rules without counting or a
root (roadmap item 753). The run compares its index with the last one, clears the
contexts that hold an expression whose rules differ and the contexts that reach them,
and answers as a classification that starts again, which `tests/dl_incremental.rs`
checks on generated ontologies, the fixtures of items 603 and 897 and ORE files on 1, 4
and 8 threads. Other changes, Horn ontologies with individuals and runs with a bound on
their derived conclusions start again, and so does a kept run that passes its memory
budget. A classifier whose tier was decided over the expressions of a removed axiom,
such as a self restriction that kept a union from the disjunctive rules, now decides it
again. Items 953 and 955 follow the bounded runs and the steps a kept run repeats. In a
development measurement on a laptop a run after a single-axiom edit of the Gene Ontology
takes 143 ms against 219 ms for a classification that starts again on four threads, and
6.4 against 42.8 ms on `ore_ont_12141` with the disjunctive rules. An edit that clears
most contexts costs more than starting again, which item 954 follows.

The Horn rules classify ontologies with individuals, functional data properties and top
properties, in one saturation with the EL rules of individuals, with two rules over the
predecessors of a context that stands for one element and a fact for a universal
restriction on the top property. The disjunctive rules keep their condition. An at-least
restriction above one beside individuals is left out and reported (roadmap item 692).
On the development files with individuals the rules take 1.2 to 1.6 times the time of
the EL rules alone, and more on assertion-heavy files, which roadmap item 869 follows.

With the Horn rules a property chain composes a pair of links into the least properties of
its result. The mirror image of the transitivity of a symmetric property, which the Horn
rules add, had composed every link a second time by the property's inverse, so
`ore_ont_8737` of the ORE 2015 DL sample passed its Horn budget and classified again by
the EL rules alone, leaving its symmetric and inverse property axioms out. On atlas on
four threads it now classifies with the Horn rules in 13.9 s instead of 21.9 s, with every
axiom taken, and `ore_ont_16744` in 3.9 s instead of 26.2 s, with 446 million conclusions
instead of 2.23 billion by median and a peak resident set of 3.0 instead of 9.6 GiB. The
210 files of the ORE 2015 DL development set that classify keep their taxonomies. GO and
ChEBI lite keep their taxonomies and classify within 2% of the base by median on one and
four threads, and roadmap item 968 follows ChEBI lite's 1.9% on four threads. This is
roadmap item 962.

With counting, an exact or minimum cardinality in a negative position, the form of a
definition's right-to-left direction, is the calculus's own at-most clause with the
neighbours in its body, in place of a clause of every context with a holder, and an exact
cardinality of one is an existential restriction in a negative position, so that no
context speculates about its predecessor's type. A product of the at-most and predecessor
rules derives each distinct conclusion once and charges its record to the memory budget.
The new clauses take the simple-role check that the at-most clauses take. Counting
stays off by default, since the three counting files of the ORE 2015 DL development set
still pass its bound and classify again without it. This is roadmap item 728, and the
calculus change that remains is item 894.

A counting run of the disjunctive rules without individuals orders its number
restrictions by entailment. `Limits::number_order` controls the order. It is on by
default, it changes nothing in a run that does not count, and false turns it off. Each
minimum cardinality in a positive position gets a name, the run tells itself that `≥m r.F` entails `≥n s.G` when
`m ≥ n`, `r ⊑ s` and `F ⊑ G` are told and that it contradicts `≤k s.G` when `m > k`, and
a context that holds a minimum makes no witnesses for a minimum that it entails. With it
the two versions of the Protein Ontology in the ORE 2015 DL development set classify with
counting and give HermiT's and Konclude's taxonomies, 6.3 and 6.5 times faster than
Konclude 0.7.0 on four threads. ore_ont_6485 still passes the bound, and its
classification with counting requested, the failed attempt and the run without counting
together, takes 3.1 times as long with the order, 576 ms against 184 ms on one thread,
which roadmap item 896 follows. Counting stays off by default. `el_classify` takes
`--no-number-order` to turn the order off. This is roadmap item 894.

A counting run gives the compound qualifier of a maximum cardinality of one or more, and
of a minimum or exact cardinality of two or more in a negative position, a name of its
own. Before, such a restriction whose qualifier was an intersection or an existential restriction that no other axiom
named counted no neighbour, and the run reported an answer that missed the restriction's
consequences as complete. `A ⊑ ≥2 r.C`, `C ⊑ P`, `C ⊑ Q` and `A ⊑ ≤1 r.(P ⊓ Q)` left `A`
satisfiable. Counting those neighbours costs work on ontologies with such qualifiers, and
the generated fixture `shiq-038` now passes the default bound of the counting run, at
815,758 conclusions against 246,957, and classifies again without counting. The ORE 2015
DL development set keeps its taxonomies, and no change of its times was observed. This is roadmap item 897.

A context of the disjunctive rules that has processed 256 of its clauses in one activation
gives way to the contexts its worker woke, after it has sent the products of the links
and propagations of that activation. On one thread a context that equated its
successors under a maximum otherwise finished that work before a successor without a model
could close it. A generated ontology of item 897 derives 29,625 conclusions on one thread
where it derived 2,122,545, and seven of 750 generated ontologies come within the default
bound of the counting run on one thread, with none leaving it. The fixture `shq-041`
finishes without the order between number restrictions, where it passed any bound. The
ORE 2015 DL development set keeps its taxonomies with and without the order, and the
failed counting attempt of ore_ont_6485 is cheaper. Its classification with counting
requested takes 157 ms on one thread with the order against 123 ms without it, 1.28
times as long, where it took 576 against 184 ms.

A run of the disjunctive rules that has a bound on its derived conclusions now proceeds
in steps. Such a run is one that counts, the run without counting that follows it past
the bound, or a rooted run. A step activates the waiting contexts on the workers and
delivers their messages at its end in a fixed order, and the bound is compared between
steps. The run then derives the same conclusions and answers in full or falls back in the
same way on every number of threads, and it does not repeat on one thread an attempt that
passed the bound. `Limits::dl_steps` controls the steps and is on by default, and
`el_classify` takes `--no-dl-steps`. A run without the bound keeps the driver without
steps, so a classification under the default limits runs as before. A rooted run and a
run with the eager strategy that counts take one thread for their saturations with the
option, which is roadmap item 951. An
inference too wide to make now marks the run past its bound with a flag. Four of them
between two checks wrapped the count before, and the run ended as complete without those
inferences. A worker of a saturation that panics, in a caller's callback for example, now
stops the run, and the panic reaches the caller. The other workers waited for it without
end before, with either driver. On `atlas` on four threads the two versions of the
Protein Ontology classify 4.0 and 4.9% slower in steps, and the three files of the ORE
2015 DL sample whose counting attempt fails classify 1.3 to 2.6 times faster, since a run
in steps does not repeat the attempt on one thread. On one thread the fallback of
ore_ont_14817 takes 10 s in steps against 132 s without them, and 222 s before a context
gave way to the contexts it woke. In steps the classification of ore_ont_6485 with
counting requested takes 213 ms with the order between number restrictions against 188
ms without it on one thread, where the entry above gives the times without steps. The counting fixtures that take less
than 10 ms take 9% longer in steps on one thread in sum and 4% longer on four, which
roadmap item 950 follows. This is roadmap item 727.

The EL saturation writes each chunk of a context's link products once for all the
contexts it goes to, checks a congested delivery's run against the destination's tables
in one inlined loop, and applies the batch an activation takes from its to-do list in
place (roadmap item 889). Every context receives the same messages in the same order. On
atlas the saturation of `ore_ont_8737` by the EL rules takes 8.9 s on four threads
instead of 13.7 s, 24.6 s on one instead of 45.0 s and 7.4 s on twelve instead of 9.3 s,
ChEBI lite classifies 8 to 14% faster and GO 1 to 3% faster, and the taxonomies of the
298 ORE 2015 EL files, GO, ChEBI lite and `ore_ont_8737` are unchanged. An
open-addressing table for large sets measured no faster and was reverted. The filter's
remaining cost is item 956.

A transitive role whose equivalent roles compose alike, and whose left partners compose
again with a further link by it, now composes its chains left-linearly. A link of such a
role that a chain composes from two links by its equivalents keeps no forward link at its
source, so a middle context no longer derives the role's closure again, and the
saturation stores the same backward links (roadmap item 956). On forge the saturation of
`ore_ont_8737` takes 0.94 s on four threads instead of 8.22 s, 2.99 s on one instead of
25.41 s and 0.70 s on twelve instead of 7.05 s, with a peak resident set of 2.3 instead
of 6.3 GiB on four threads, and ChEBI lite classifies in 0.48 to 0.81 times the time.
The taxonomies are unchanged. `ore_ont_13482` classifies 2.5% slower on four threads and
`ore_ont_9855` 1.0% slower on one, which item 1224 follows. `SPARKLES_LINEAR_CHAINS=0`
turns the composition off for measurements.

### Ask latency

An ask whose question names an ambiguous mention now asks which one is meant before it
reads the schema, the stored examples, the predicate use and the communities of the
linked entities, which only a draft uses. With type hints the schema is still read
first. A
clarification arrives in about 0.45 s instead of 1.0 to 1.2 s from a fresh
`sparkles ask` process on DBpedia, and in 0.15 s instead of 0.29 s from a running one.
Draft prompts are unchanged. The `ground` event of a clarification lists the linked
entities only, and its `usage.grounding` reports no schema terms or examples (roadmap
item 318). `scripts/eval-ask --profile-stages` records the Ask stage diagnostics of
each evaluation child.

### Compatibility

`sparkles serve --config` accepts multiple JSONC and YAML documents. The
`--deployment` alias accepts the same inputs. Version 1 manifests use `pinned`
for startup overrides in place of the former top-level `locked` array.
`sparkles config check` validates the server configuration when no import
source is given. The `config check fuseki PATH` form keeps its import report.

The OpenAPI description of `PATCH` on a change request no longer lists `merged` for
`status`. The server always refused that value with `409`, so no working request changes.
It now lists the `quota` compaction reason and the `notifications` and `connections` server
settings kinds, which the server already returned. A generated client that treats these
enums as closed needs to be regenerated.
The refusals of `/{ds}/queries/{name}` are described in OpenAPI as a union of the error
object and a GraphQL response, which a stored GraphQL query answers with (item 37). The
errors of stored SPARQL queries and updates keep their members, but a client generated
from the description has to tell the two apart.

`ReportScope.graph` of the `sparkles` crate is now an `Option<String>`, and
`within.reports.graph` is optional in the graph overview types of the HTTP API, the
JavaScript engine and the web UI. An overview that is refused for lack of access leaves the
graph's name out, so every such refusal reads the same.

`sparkles --version` keeps its one-line output. `sparkles version --verbose`
and `sparkles version --format json` report the build and supported file
versions. The server information response includes the commit and target
for callers who can see the version.

Python `sparkles.build_info()`, JVM `Sparkles.buildInfo()` and Node.js `buildInfo()`
return the same report for the binding's native library. The release workflow's Linux
server archives now report their commit instead of `unknown`.

The API checks protect the current HTTP and CLI contracts alongside the
earlier development baseline. They also check Rust facade exports, library
operation mappings and mapped Python, Node and JVM signatures.

`sparkles_client::Error` has the new variant `RateLimited` for a request that was held back
and not sent. A `match` on it without a wildcard needs a new arm. `Dataset::run_stored` counts
as a write, so a client built with a prebuilt `http_client` refuses it. Such a client needs
`http_client_builder` instead.

The dataset settings routes can return the settings kind `backup`. Clients that match a
closed set of kinds must accept it.

A watch in the answers of the `/$/watches` routes can have the scope `inferred`. Clients that
match a closed set of scopes must accept it.

A fact in the answer of `POST /{ds}/recall` can have the review status `proposed`, which
the OpenAPI document now lists. Clients that match a closed set of statuses must accept it.

DESCRIBE status can return `query:NAME` for a registered handler. Clients that
match a closed set of modes must accept those names. The Rust `DescribeMode`
now owns a handler name and no longer implements `Copy`. RDF upload and Graph
Store POST and PUT routes accept `dryRun=estimate` alongside the existing boolean
values. Only that new request returns the `DryRunEstimate` JSON shape. Generated
clients matching the response union exhaustively need to handle that variant.
Persisted query handlers use `describe.json` format 2. Built-in modes retain format 1.
Rust callers that construct query or write options exhaustively must supply
the new handler or bulk preview limit, or use the defaults.

`sparkles::guard::WriteOptions` has the new public field `load_progress`. Rust callers
that construct the struct with every field must set it to `None` or use
`..Default::default()`.

The Rust `sparkles::vector::Projection` has a new public field `readable`, which tells what
the projection read and holds the memory credit of a restricted view. Code that builds a
`Projection` with a struct literal, or destructures one without `..`, has to name it, and
`Default::default()` is its value for a projection of the whole dataset. The signatures of
`vector::projection::project`, `Store::vector_projection` and
`VectorIndexes::projection_admitted` are unchanged.

The local forms of `branch relink` and `clone` still take `--loc`. Remote relink
takes `--server` with `--dataset`, and archive import takes `--from-archive`.
The CLI contract now makes `--loc` conditional for both commands. The
`queries` subcommands also retain `--loc` for local use and accept a server
and dataset for remote use.

Four reasoner functions of the Rust API return a `Result`, whose error means that the
store could not be read. They are `Cache::witnesses`, `Cache::derivation`,
`CompressedClosure::same_as` and `CompressedClosure::equiv_class`. Each used to answer as
if the fact, the derivation or the equality were absent, and `Ok` holds the value it
returned before. `GET /$/graphrag/{ds}` leaves `budget.usedToday` out when the token
ledger cannot be read, and that answer and the review inbox can hold an `errors` array.

A disabled full-text or spatial index can report `state` and `degradedIndexes`
when its settings cannot be read. Both status responses keep `enabled` as the
discriminator for generated clients.

The OpenAPI descriptions of Explain, stored queries, Ask, query checks, empty-result
diagnosis, graph groups and facets keep boolean values for `reasoning` and list the
same string values as SPARQL queries. The Rust client
retries a submitted write only when a complete JSON refusal explicitly confirms
that the write did not commit and permits a retry.

The OpenAPI description of `POST /{ds}/update` includes existing marked write
preview reports for `412`, `422` and `507`. The `412` report applies when a write
precondition is evaluated. A preview report has an object-valued `commit`. An ordinary
budget error or a preview of a budget refusal can carry `budget`. A storage-full
response can carry `code: "storage-full"` without `budget`.

`sparkles backup create --loc DIR --dataset NAME` still records one database
under the supplied name. With `--data` or `--server` in place of `--loc`, the
command accepts repeated `--dataset` flags to select several databases.

The CLI contract of `scripts/api-compat.py` records a hidden flag or command with
`hidden: true` instead of leaving it out. A flag that becomes hidden still parses, so it
is not reported as removed, and its later removal is.

`serve` without `--watch-config` now watches its reloadable configuration files on Unix.
`--watch-config=false`, `--no-watch-config` or `SPARKLES_WATCH_CONFIG=0` restores the
previous behaviour, and the Helm chart passes `--no-watch-config` when
`server.watchConfig=false`. A new spatial index configuration defaults to `"wgs84": true`,
and a `geo.json` that leaves `wgs84` out keeps it off as before. The `default` memory profile's
caches are smaller on hosts with less than about 8.3 GiB unless a flag sets them, and
`--memory-profile small` lowers the derived table cache from 256 MiB to 64 MiB. An empty
dataset name in `POST /$/datasets` answers with a message that names `dbName`.

`--dim` of `sparkles index vector create` and `sparkles vector create` is optional. Without
it, a local create takes the dimension of the vectors that the predicate already holds,
and a create on a server sends no dimension, so the server infers it as
`PUT /$/vector/{ds}/{name}` does. A command line that passes `--dim` parses and behaves as
before.

`sparkles update` rejects explicit local and remote target options together with
status 2 before reading the input. Explicit `--loc` takes precedence over
`SPARKLES_SERVER`. Remote updates still require `--dataset`, and a saved login
supplies credentials after a server is selected.

`sparkles query` rejects explicit target selections that combine a local store,
RDF files or remote options. A remote option without a server also fails with
status 2. On a remote query, `--dataset ds@branch` and `--branch` can name the
same branch, and different non-main selections fail with status 2. Explicit
local stores and RDF files still take precedence over `SPARKLES_SERVER`.

Remote queries reject explicit local-only query options with status 2 before
reading input. Live queries also reject explicit execution, timeout, reasoning,
DESCRIBE and aggregate error options. The live route still uses the server's
query settings and supports `--results json` for event output.

Combined configurations add the `combined` write-summary language with a `guards`
array. Clients reading status for a dataset with both validators can read the
configuration and status sections for each language. Standalone guards retain their
existing response fields.

- A stored query definition's `kind` can be `UPDATE` in reads. A PUT sends the new
  `StoredQueryInput` schema, whose `kind` accepts `query` and `update` as well as the
  SPARQL forms. `PUT` and `DELETE` on
  `/$/queries/{ds}/{name}` are open to every reader of the dataset for private
  definitions, while a dataset definition still needs a dataset admin. The `results`
  member of `StoredQuery` and `StoredQueryInput` is typed as the format string it holds.
  `POST /{ds}/queries/{name}` takes the write parameters of `/{ds}/update` and documents
  its update reply beside the query results, and answers `409` when its form body names
  a version of the other kind than the one it was admitted as.

- The enabled full-text index status can include an optional `pendingConfig`
  field during online configuration. Existing status fields and the disabled
  response retain their previous shape.

- `DlQueryRequest`, `KeptQuery` and `DlReasoningUsed` in `sparkles::handles::ontology`
  add a public `el_only: bool` field for EL-only (ELK) classification and DL queries
  (roadmap item 694). Callers using `DlQueryRequest::new` or `KeptQuery::default` keep
  their existing defaults; downstream exhaustive struct literals or patterns must include
  `el_only` or `..`. In the JVM bindings (`io.github.kclejeune.sparkles.jena`),
  `DlQuery`, `ClassifyQuery` and `KeptClassificationQuery` add `elOnly: Boolean = false`
  to their primary constructors and keep the Java `@JvmOverloads` constructors. Code
  compiled against an earlier build of the JVM bindings must be recompiled, including
  callers of `DatasetGraphSparkles.prepare`. Kotlin callers invoking untyped callable
  references (`::DlQuery`, `q::copy`) without an expected function type and Java source
  callers of `copy(...)` must pass `elOnly`. For `KeptClassificationQuery` they must also
  pass `assertions` after it, and `false` keeps the default. HTTP, CLI, Python and Node.js
  contracts remain backwards compatible.
- Layered dataset settings responses can return `evidence` as the `kind`.
  Clients that exhaustively handle the former kinds can regenerate their types
  from the updated OpenAPI document. Dataset administrators can declare and lock
  evidence settings and reconcile drift through the layered routes (item 508).
- A classification that omits `assertions` reads the assertions the store or the file
  holds with the terminology (item 1279). This holds for `ClassifyRequest::default()`,
  `POST /$/ontology/{ds}/classify`, the Python, Node.js, JVM and FFI bindings,
  `sparkles ontology classify` and a chained `classify`. Such a run can now answer
  `inconsistent`, be refused under `strict` or end the CLI with a failure status where it
  answered before, and a run over assertions with logical content is not kept or reused.
  A run with `target` that omits `assertions` refuses with `409` any commit between the
  classification and the write. Every classification counts the triples of a SWRL rule
  as unmapped, so an ontology with a rule answers incomplete even when the rule has no
  atom list, whose triples already counted. Pass `assertions: false`,
  `?assertions=false` or `--no-assertions` to classify the terminology alone as before.

The unreleased Rust snapshot, mask and access-control surface changed under roadmap item
1307; HTTP and CLI wire contracts are unchanged:

- `PreparedView::{snapshot, access}`, `BoundEvidenceView::{snapshot, shared_snapshot}`,
  `Snapshot::{mask, counts}` and `access::triples::apply` are now crate-private. Migrate
  to `BoundReadSource`, `BoundEvidenceView::prepare_view`,
  `Reads::{from_prepared, from_evidence}`, and the non-escaping accessors on
  `PreparedView` and `Snapshot` (`has_mask`, `mask_id`, `mask_key`, `hidden_quad_count`).
- `GuardDecision::exempt_controlled` now takes `&GuardSnapshot<'_>` instead of
  `&Arc<Snapshot>`. Migrate providers to `GuardSnapshot::{commit, content_key,
  lookup_iri, scan, with_term}`.
- `GraphGuard` now carries a crate-private `bound_to` stamp, breaking downstream struct
  literals (including `..Default::default()`). Construct guards with `GraphGuard::new`,
  `GraphGuard::with_decider`, `Graphs::guarded` or `Graphs::guarded_by`.
- `WriteTxn::graphs` is removed. Use `WriteTxn::prepare_read_view`, which returns a
  writer-scoped `PreparedTxnView` and `ScopedQueryResult`.

The experimental Rust memory-admission API uses an opaque `ParentHandle` in place
of `Arc<dyn MemoryParent>`. Parent leases, live credit, query contexts and reasoner
budgets accept that same handle. Consumers share it with `clone()` and compare
parents with `same_parent()`; raw Arc and Weak conversion is unavailable. A paid
backend uses `MemoryDomain::parent_with_header`, whose release callback borrows
the live handle for reentrant admission. The compatibility `parent` constructor
retains its two callback arguments but does not certify admission of separate
captured allocations. This is an unreleased Rust source API change; HTTP and CLI
wire contracts are unchanged.

The adopted HTTP, CLI and public library compatibility policy is documented.
HTTP descriptions and the standard CLI command tree have compatibility guards against
a commit-labeled development baseline. No published release baseline exists.
Library and binding checks, broader machine-readable contracts and deprecation
signals remain incomplete.

`GET /$/ready` and `GET /$/ready/{ds}` can report the status `degraded`, which spec
C01 reserved. A server reports it when a dataset failed to open at startup. Such a
dataset, including one in a format this release does not read, now makes the server
not ready unless `serve --ready-ignore-failed` is set. `/$/ping` answers as soon as the
listener is bound, before the datasets open, so it no longer means ready to serve.
Health checks follow one model. Liveness, and a startup check that waits for the
process, use `/$/ping`, so that nothing restarts a slow or degraded server. Readiness
uses `/$/ready`. Deployments with several datasets that should keep serving when one
fails set `--ready-ignore-failed` and use `/$/ready/{ds}` for the datasets they route or
monitor. Scripts, clients and probes that used `/$/ping` as ready to serve move to
`/$/ready`. The Helm chart's startup probe now asks for `/$/ping`.

The `expect` heads of `POST /$/merge/{ds}`, `POST /$/cherry-pick/{ds}` and
`POST /$/revert/{ds}` are unsigned 64-bit integers. A malformed `expect` object, head or
branch UUID, or a null in their place, now returns `400` instead of being ignored.
Omitted fields and an empty object keep their previous meaning.

The `--mode` flag of `sparkles ingest` accepts `claims` (item 651). Every value it
accepted before parses and behaves as before.

The channel `type` of `GET /$/notifications` and of a test send's answer can be
`email`. Clients that match the type against `webhook` and `ntfy` alone need a case for
it.

Pre-v1 simplification trims superseded HTTP routes, query modes, CLI flags and legacy
subcommands:

- SPARQL query, stored query and algorithm routes accept `execution=auto` (the default)
  and `execution=streaming`; `execution=eager`, `serve --default-execution` and the
  `eager` choice on `sparkles query --execution` and `sparkles reason query --execution`
  are removed now that all queries execute through the cursor engine.
- Pre-C19 duplicate settings write routes `PUT /$/assistant/{ds}`,
  `PUT /$/evidence/{ds}/settings`, `PUT /$/ingest/{ds}/settings` and `PUT /$/memory/{ds}`
  are removed in favour of the layered `/$/settings/{ds}/{kind}` routes. The library
  operation `evidence.configure` remains available directly in Rust and bindings.
- `sparkles serve` removes `--no-watch-config` (use `--watch-config=false`),
  `--no-warm-up`, `--no-code-prefault`, `--idle-release-ms`, `--request-cpus`,
  `--http-compression-level`, `--http-compression-algorithms` and the hidden
  `--auto-compact-*` tuning flags, and renames `--views-memory` to `--views-memory-mb`.
- Global flags `--no-group-commit` (use `SPARKLES_GROUP_COMMIT=0`) and
  `--wal-prealloc-kb` are removed, along with the legacy subcommands `geo-index`,
  `text-dict`, `text-index`, `vector` (replaced by `sparkles index`) and `vocab-index`.
- `sparkles mcp` aligns its limits with `sparkles serve` (`--max-bytes` and
  `--result-max-rows` replace `--mcp-max-bytes` and `--mcp-max-rows`) and removes
  `--mcp-profile` and `--mcp-tools`.
- `sparkles history --format` removes the `json` alias (`ndjson` is canonical), and
  `sparkles infer` / `sparkles reason` remove the hidden `--equality` flag.
- Default `OutboundPolicy` response and per-query transfer caps tighten from
  `256 MiB` / `1024 MiB` to `32 MiB` / `128 MiB`.
- Triple-access protections remove the legacy `hide_inferences` boolean; use
  `inferences` (`"hide"`, `"show"`, or `"supported"`, default `"hide"`).
- Transport-free `AgentMemory` moves to `sparkles::agent_memory` (removing the
  `sparkles-mcp` dependency from `sparkles-py` and `sparkles-node`), and Rust and
  language bindings map engine errors through canonical
  `sparkles::error_class::ErrorCategory`.
- The npm scope changes from `@sparkles-rdf` to `@sparkles-db` (`@sparkles-db/common`,
  `@sparkles-db/client`, `@sparkles-db/engine` and its platform packages), and the PyPI
  package name changes from `sparkles-rdf` to `sparkles-db`. In Node.js,
  `Dataset.queries.run` updates its inline `import('@sparkles-rdf/common').QueryOptions`
  type annotation to `import('@sparkles-db/common').QueryOptions`.

### Added

Query-time reasoning keeps its derived tables across commits that change nothing the
rules read or give (roadmap item 19, F17 §6.2). The schema, its completeness proof, the
equality stage table and each demand's table of the commit before answer the next
commit when no quad that differs between them in the input graphs is a schema, RDF list
or `owl:sameAs` fact, unifies with an atom, builtin read or head of the specialized rules,
or holds a rule constant the store has gained. The check walks the differing quads with
the new `Delta::changes_since`, which passes over the key-set leaves two snapshots share.
A view's anchor keeps a clone of its commit's delta, which trades the key-set nodes that
later writes replace for the time of deriving again. The MCP tools `sparql_query` and
`explain_query` take `reasoning` as a mode, `materialized`, `demand` or `auto`, with
`reasoningProfile` and `maxDerived`, and say what a query derived. The Fuseki converter
reads `jr:ruleMode` from a `ja:InfModel` and makes the hybrid mode, Jena's default, `auto`
over the materialization, the backward mode `demand` with nothing materialized through the
new `sparkles infer --query-default MODE --query-only`, and the forward modes materialized.

Incremental views and live queries maintain `MIN`, `MAX`, `GROUP_CONCAT`, `SAMPLE`,
`HAVING` over them and correlated `EXISTS` instead of evaluating the query again at each
commit (item 418). The group operator keeps each group's values as an ordered multiset,
and a correlated `EXISTS` is evaluated by the query engine for the rows a commit can have
changed. A view's `GROUP_CONCAT` lists a group's values in their `ORDER BY` order. View
checkpoints written by earlier releases for queries with these operators are refused by
their compiler fingerprint and the views are built again.

Durable jobs (item 339, C26 Phase 1). A dataset keeps accepted work in a job ledger, with
its definitions in `jobs.json`. `Dataset::jobs()` and the routes under `/$/jobs/{ds}`
submit runs with an idempotency key, lease them to workers with a bearer token and a lease
generation, and publish a worker's quads with the publication record, the source
checkpoint and the run's completion in one commit, so a retry after a lost response or a
crash never duplicates its effects. A restart fences every earlier lease by boot epoch
before the process admits a claim. A lease deadline counts only once the transition that
grants or extends it is the run's committed version, so a refused renewal never extends
a lease. Enabling jobs raises the dataset's `minimumReader` to 9, so older releases
refuse to open such a dataset. The private import transport now names its destination
reader as `IMPORTED_DESTINATION_READER`, one above `DATASET_READER`.

The job ledger lives in a control keyspace of the main store (item 933), outside the RDF
dataset, so no query, listing, statistic, index, export, validation, merge or history
reads or counts it and no read surface needs an exclusion of its own. A publication
writes its records in the same write-ahead log record as its quads, and a transition
without quads is a frame of `control.log` that creates no commit, so a publication whose
quads make no net change reports `committed: false`. The settings' `maxControlBytes`, 256
MiB by default, bounds the ledger held in memory by refusing new submissions. A backup
captures the ledger at the captured commit, a restored dataset pauses its restored runs
before it admits a claim and answers `jobs-recovering` while it does, and `POST
/$/jobs/{ds}/recover` resumes selected paused runs. A clone starts with an empty ledger.
The `hidden` visibility of the managed-graph registry stays reserved and refused.

C26 Phase 2 adds the transactional application outbox and recurring jobs. Job
publications can record signed webhook events atomically with their quads and
checkpoint. The server rechecks destination and graph grants before each attempt
and retains the event ID through retries and dead letters. Rust and HTTP expose
recurring definitions with interval or UTC cron schedules, missed-slot policies
and pause and resume. Restores hold pending deliveries and schedules for explicit
operator recovery. Outbox settings and recurring records require dataset reader 12.

`reasoning=auto` chooses per pattern between the materialized inferences and derivation
on demand (item 19, spec F17 Phase 2). A fresh materialization with the query-time
profile, rules and inputs is read, a stale or absent one is derived around, a pattern
whose rules include a Jena backward rule is derived, and EXPLAIN shows each pattern's
source with estimated costs. A query over a fresh materialization whose rules hold no
backward rule starts no reasoner session. `PUT /$/reason/{ds}/query` sets the
dataset's query-time reasoning: the default mode of a query that names none, the profile
and rules, the input graphs, a derivation budget and whether `auto` may read a stale
materialization. `serve --query-reasoning NAME=PROFILE`, `sparkles infer --query-default
MODE` and `sparkles query --reasoning auto` are the CLI's forms. The setting lives in
`query-reasoning.json` with the version member `queryReasoningFormat`.

Scratch branches of MCP agents have limits and warnings (item 435). `create_branch`
takes `keep: true` for a branch that never expires. The memory settings gain
`scratchBranches.maxPerPrincipal`, which caps the scratch branches each principal has in
a dataset and refuses `create_branch` past it with `409 scratch-branch-limit`, and
`scratchBranches.notifyBefore`, a window before expiry in which `list_branches` marks a
branch `expiresSoon`, the new `sparkles://{ds}/branches` resource and the memory brief
name it, and `memory.review.pending` names the ones with unmerged commits as a condition
of its own. `PATCH /$/branches/{ds}/{name}` with `scratch: false` clears a scratch mark
and needs `admin`.

Community reports can read a review policy's accepted projection (item 652). The
`graphrag` settings member `reviewPolicy` names a review policy of the dataset's evidence
settings, and a build or refresh then reads the policy's output graph with the projection's
graphs, never another evidence graph, and admits an accepted fact only with a claim the
principal may see. A run is refused before any model call on a store without activated
configuration history and for a policy the principal cannot use. Each finding records
`gr:citesClaim` and `gr:citesDecision`, a report records `gr:reviewPolicy`,
`gr:policyVersion` and `gr:evidenceConfiguration`, and its activity names every claim,
decision and child report it read with `prov:used`. The footprint lists the policy's
decisions and supports graphs and the readable proposal graphs. A withdrawal, reversal or
superseding decision rewrites the reports that read it and their ancestors at the next
refresh, and a new policy version rewrites every report. `GET /$/graphrag/{ds}/community`,
`community_reports` and a global answer's `reports` carry `reviewPolicy` and each
finding's `claims` and `decisions`.

The automatic refresh of reports read under a review policy runs a private check (item
652). A change of the policy's decisions or supports graph, a withdrawal in a proposal
graph, read from the change feed without the principal's view, another evidence
configuration, a reload of the access policy and a server start each make a check due,
and so does a principal's feed that cannot count the changes. The check runs a refresh's
preparation and plan with no model call, commit, state change or task, and starts a
refresh only when a report's input or the hierarchy changed. The principal's feed no
longer starts a refresh by itself for a decision, support or withdrawal it lists.

Roadmap item 826 gives the eager executor and the cursor one grouping operator over an
accumulator trait in `sparql/group`. COUNT, SUM, AVG, MIN, MAX, SAMPLE, GROUP_CONCAT,
ARQ's variance and standard-deviation aggregates and their DISTINCT forms keep running state per group in both
modes, on one key or several and with expression arguments, and EXPLAIN marks such a
grouping `[incremental]` in either. An eager `[incremental]` grouping whose groups do not fit the budget
of a query that may spill runs as the cursor's grouping and spills in partitions instead
of failing. On forge with one thread, eager `expr-bind-group` takes 0.839 of its earlier time,
`expr-agg-arg` 0.888 and `group-avg` 0.906.

Roadmap item 825 gives the eager executor and the cursor one join-kernel library. The
hash, keyed and merge kernels of `sparql/join` and one galloping search serve both
modes, the `merge_left_join` switch selects the merge OPTIONAL without a condition in
both and EXPLAIN names the algorithm that ran, a hash join's OPTIONAL condition is tested
once per chunk of candidate pairs in both from the ids of the candidate rows without
decoding their terms up front, and an eager hash join whose table does not
fit the budget of a query that may spill partitions its inputs to disk through the
cursor's join instead of failing.

Roadmap item 791 adds Nemo 0.10.1 as the reference for the `owl-rl` materialization. The
flake builds it from its checksum-pinned release binaries as `.#nemo`, and
`scripts/rl-reference/owl2rl.rls` writes the OWL 2 RL/RDF rules of OWL 2 Profiles for it.
`mise run test:rl-reference` compares the closures triple for triple on the W3C OWL 2 RL
test cases, and `mise run bench:rl-reference` does so on LUBM or OWL2Bench before it
times full materialization and incremental insertion and deletion. The closures are equal
on LUBM(1), OWL2Bench(1) and 66 test cases. RDFox is not a reference, because its
evaluation agreement restricts publishing benchmark results. Deleting 1% of OWL2Bench(1)'s
data triples grew to 14.1 GiB in incremental maintenance before the out-of-memory killer
ended it, and roadmap item 798 covers it.

Roadmap item 651 adds a `claims` mode to `POST /$/ingest/{ds}` and `sparkles ingest`. It registers
the document's source and chunks as the other modes do and proposes the extracted facts
as claim occurrences of one evidence batch, with their passages and supporting evidence
links, in the same commit, so that a review policy decides what is projected. It checks
the caller's update grants, the evidence settings and `keepText` before any model call,
answers `already-proposed` for a repeat of the same source, graph and text without a
model call, and refuses an extraction over 1,000 claims as `too-large` with nothing
written. New `sourceGraph` and `proposalGraph` options choose the evidence graphs.
`sparkles::evidence::propose` takes ordinary changes outside every managed graph to
publish in the batch's commit. The evidence rendition keeps its text, so a claims
ingestion stores the text in its chunks and again in the evidence graph.

Users can watch an entity or its asserted subtree (item 619, spec U12). The server keeps
watches in `<dataDir>/watches.json`, format 1, and a follower thread matches each watched
branch's commits in order, walking upward from each changed IRI through the hierarchy
before and after the commit. The routes are `/$/watches`, and every answer is filtered by
the caller's current access. The ontology editor's entity frame has a Watch button, the
new Watches page lists the matched commits with links to each member's History view, and
the top bar shows the unread count. An email channel with `"watchers": true` mails each
owner's matches in a dataset, gathered over `watches.batchSecs`, to the owner's verified
address as the event `entity.changed`, which no route carries. The address comes from the
new `email` member of `[[users]]`, the OIDC `email` claim with `email_verified`, or the
header that the new `[proxy] verified_email_header` names. Each attempt rebuilds the
message from the watches and the owner's access at that moment. The `notifications` kind
gains the `watches` member with `maxAncestors`, `largeCommit`, `identityMaxAgeDays` and
`batchSecs`, and `GET /$/notifications` gains the count of watches per dataset.

Ontology reads resolve imports within the dataset (item 624). An `owl:imports` IRI
resolves to the graph the dataset's import map names, then to the graph the IRI names, then
to the graphs of a resource catalog vocabulary whose namespace matches it. The map is kept
in `ontology-imports.json`, format 1, and `GET` and `PATCH /$/ontology/{ds}/imports` read
and change it. `POST /$/ontology/{ds}/imports/catalog` loads an OASIS XML catalog with its
files in one commit, and `POST /$/ontology/{ds}/imports/fetch` fetches an import into a
graph through the outbound policy and records its ETag and digest. The summary lists the
imports closure with its cycles, and its entity tag changes when the map does. The
ontology editor's Imports tab shows the closure and the map with these actions, and a
switch includes or excludes imported axioms in every view.

The ontology editor has a Bulk edits tab (item 626). It finds and replaces text across
labels, every annotation or one property, as literal text or a regular expression, with a
language filter and a scope of the whole graph or an entity list. It sets or removes an
annotation on the entities of a list and moves the listed classes under a new parent or to
the top, refusing a cycle. Each edit is one previewed commit through the editor's preview
and undo stack, and an edit of more than 1,000 changes is refused with its count.

The server page has a Notifications section (item 46, spec C21 Phase 3). Server
administrators list, add, edit, test and remove notification channels and routes, see
each channel's secrets, queue and last delivery, and read the active conditions and the
recent deliveries. The OpenAPI description gains the `NotificationsSettings` and
`NotificationChannelSettings` schemas that the section builds its form from.

Failed background backup operations raise notifications (item 46). A backup started
by hand that fails, a policy run that stops on an error, cannot start or fails its
retention, a verification that fails or finds a damaged backup, and a GC that fails or
cannot start now notify, as a failed policy run already did. The new event types
`backup.verify.failed` and `backup.gc.failed` are keyed per repository, and
`backup.overdue` fires when a policy has missed two scheduled runs since its last
success.

Notifications have an email channel (item 46, spec C21 Phase 2). It submits a message
over STARTTLS on port 587 or over TLS on port 465, authenticates with SASL PLAIN with a
password from a secret, and never sends in the clear, so a mail server without
STARTTLS is refused. A `4xx` reply is retried and a `5xx` reply is not. The subject is
the notification's title and the plain-text body holds its summary, link and data. The
SMTP client is part of the server and adds no crate to the tree.

The ontology editor's entity frame has a History view (item 620). It lists the branch's
commits that changed a triple naming the entity in the editor's graph, newest first and
in bounded pages, opens each to the axioms mentioning the entity that it added and
removed, and reverts a commit as one previewed commit for a caller who can write the
branch. `GET /$/ontology/{ds}/diff` takes `entity` to keep only the axioms that mention
one IRI. A change set names a subject that has neither an `rdfs:label` nor a
`skos:prefLabel` by its `sh:name`, so the shape editor's preview names a shape as its form
does.

The ontology editor's entity frame has a Discussion view (item 618) with comment threads
on the entity and on its axioms, `@` mentions, replies, resolve and reopen, and a
Discussions tab lists an ontology's threads. Threads are W3C Web Annotation RDF in a
named graph beside the ontology graph on the branch, such as
`urn:x-sparkles:discussions:http://example.org/uni`, and each comment, resolve or reopen is an ordinary
commit. Comments therefore appear in history and exports, protected branches refuse
them, and writing one needs `write`.

The derived-table cache has a process-wide `--derived-table-cache-mb` budget and
metrics-protected capacity, occupancy, hit and miss counters in the server statistics.

The ontology Header and browser landing page have on-demand metrics. They show axiom
counts by type, distinct signature entities and four OWL 2 profile reports, including
streamed instance assertions, at one authorized graph and revision scope. DL notation
is a conservative containing logic with an explicit unknown state for incomplete
imports, invalid mappings and unsupported notation. The summary accepts `metrics=true`
over HTTP and through the shared Rust JSON operation. Ordinary summaries retain
their existing work.

The UI shares rendering preferences across the ontology and thesaurus editors, browser
and query results. Viewers choose labels, prefixed names or complete IRIs and an ordered
language list, saved in the browser. Query tables batch label lookups for visible rows
at the result's branch and commit. Missing labels and failed lookups keep a prefixed
name or the complete IRI visible, and copying keeps the original RDF term.

The disjunctive classification rules take ontologies with individuals and nominals
through the rooted run of F24's sixth phase when `Limits::rooted` asks for it, which is
off by default (roadmap item 804). The run departs from the journal calculus of Tena
Cucala and others in four recorded ways, and F24 gives each its rationale, its soundness
argument and its measured effect. Its completeness is not proved, and every answer it
gives is entailed. A rooted run without counting stops at 524,288 derived conclusions,
which `Limits::dl_work` changes, and classifies again without the rooted rules, which
gives the answer a run without the option gives and sets `dl_rooted_over` and
`dl_over_budget`. With the option on, 45 of the 50 nominal fixtures of the phase's gate
give HermiT's taxonomy and the other five fall back to their default answer. Those five
are item 822, the default is item 823, and keys and the universal property are item 805.
Without the option every classification gives the taxonomy it gave before.

The disjunctive classification rules can count, and `Limits::counting` turns it on. It is
off by default, because counting finishes on no real ontology of the ORE 2015 DL
development set and only delays the answer, so a default run leaves those axioms out and
reports them as before. Number restrictions, functional and inverse functional
properties, disjoint properties and asymmetric properties in an ontology without
individuals or data properties then take part in the consequence-based case analysis,
with the equalities of successors, and a run of them equals HermiT on the generated
counting fixtures that it takes whole. A run that counts stops at 262,144 derived
conclusions, which `Limits::dl_work` changes, and classifies again without counting,
leaving those axioms out and reporting them, and `dl_counting_over` and `dl_over_budget`
say so. A run that does not count has no such bound. The normalization keeps the class
beside a universal or a maximum in a clause's body, which classifies BioTop in 27 ms on
four threads where it took 350 ms. The clause stores find the premises of a literal over a
successor term by that literal, and Pred passes over a predecessor clause that a new
premise cannot enter, which takes BioTop to 23 ms on four threads and 44 ms on one with
the same inferences.

The web UI scales to large ontologies and graphs. The Workbench ontology and thesaurus trees
draw only the rows in view, with the keyboard, sticky ancestors, **Show more** paging and
selection reveal that they had, so a level of thousands of children scrolls at 16.7 ms a
frame at 10,000 rows. The ontology editor opens on its summary and the first level of classes
and no longer reads every label, every subclass axiom and up to 50,000 entities, which takes
ChEBI lite from 9.9 s to 0.9 s to its first row and from 68 MB to 0.2 MB of answers. Its page
head shows the counts as loading until the server's summary arrives. Explore holds up to
100,000 explored nodes and draws a budget of 5,000, with the WebGL view past 1,000 visible
nodes, an "N via predicate" group node for a resource with a large fan-out and a **Filters**
panel for edge types, classes, minimum degree, leaves and communities that choose what is
drawn and never read from the server. The WebGL view draws one line for the predicates between
two nodes. The [web UI at scale report](docs/benchmarks/web-ui-scale/RESULTS.md) has the
measurements, including a first call of the ontology summary route that takes 7.25 s on ChEBI
lite.

A classification can answer in part on every surface. `partial` on
`POST /$/ontology/{ds}/classify`, the JSON operation, Python's, Node.js's and the JVM's
`classify` and `sparkles ontology classify --partial` asks a run of the disjunctive rules
that its deadline or cancellation stops to answer what it proved, and `expansion` picks
their strategy. Every answer now gives `tier` and `consistency`, which is `consistent`,
`inconsistent` or `unknown`, and a partial one has `partial: true`, `complete: false` and
its open classes under `incomplete` and `incompleteCount`. `complete` and
`Classified::complete` are now also false for a partial answer, which only a request with
`partial` gets. `partial` is refused with `target` and `format=ofn`.
`sparkles ontology classify` takes `--timeout SECONDS`, notes a partial answer on stderr
and exits with status 2 for one that is otherwise clean.

The web UI asks through an Ask thread, a page at `/ui/ask` and a drawer beside any page
that `Shift+A` and the palette open with the page's resource or query as context. Each
answer folds its query, rows, sources and steps, follow-ups continue the thread, and the
history reopens threads. The Ask bar on the query page is replaced by the docked thread.
`POST /{ds}/ask` takes `thread` and `about`, and `GET /$/asks/{ds}` filters by `thread`
and returns each stored answer to callers whose grants cover the graphs it read. The
history file `asks.json` moves to format 2, which older builds refuse, so a downgrade
after an Ask leaves that dataset's history unreadable to the older build.

`sparkles ontology reason`, `reduce` and `relax` do what ROBOT 1.9.11's commands of the
same names do, with ROBOT's options, defaults, errors and exit statuses (roadmap items
634 and 635). They read a file without a database or a database with `--loc`, write
functional-style syntax, RDF/XML, Turtle or N-Triples, and chain in one process with
`classify` and `check`, as in `sparkles ontology reason --input x.owl relax reduce
--output y.owl` (item 637). On GO and ChEBI lite their outputs and the chain's equal
ROBOT's with ELK axiom for axiom.

The web UI's top-bar search is a command palette (roadmap item 631). `Ctrl+K` or
`Cmd+K` opens it anywhere, and with nothing typed it lists the viewer's recent picks,
kept in the browser, the open page's commands and the pages. A query searches entities
through the server's typo-tolerant ranking and ranks commands, pages, datasets, branches
and saved queries in the browser, and the prefixes `>`, `@`, `#` and `?`, or the chips
above the results, show one kind alone. Pages register their commands while mounted
through `useCommands`, so the Query page runs, formats, explains and saves queries, the
Ontology and Thesaurus pages start sessions, create entities, undo and redo, and the
shell switches the dataset or branch, sets the theme and opens the settings and server
pages. `/` focuses a page's own search where it has one, such as the ontology editor's
tree filter, and opens the palette elsewhere. The Query page opens a saved query from
`?saved=NAME`.

`sparkles ontology materialize` does what ROBOT 1.9.11's `materialize` does (roadmap item
636). It asserts each class's direct superclasses of the form `ObjectSomeValuesFrom(p C)`
for the properties of `--term` and `--term-file`, which take full IRIs and the OBO
prefixes of ROBOT's default context, or for every property when none is given. It runs
from a file or a database and joins chains such as `reason materialize reduce`. On GO
with part of and ChEBI lite with has role its output equals ROBOT's axiom for axiom, and
on the benchmark host it takes 3.31 s and 8.32 s, against 3.47 s and 8.77 s for `reason`.
A term is kept only when it is a URN or a URL that OpenJDK 17's `java.net.URL` accepts, as
ROBOT keeps it.

The ontology browser has an edit mode (spec U12, roadmap item 630). A caller who can write
to a dataset switches an entity's page into edit mode and changes its definition and
sources, synonyms, annotations, parents and axioms in place, or a concept's labels,
broader, narrower, related and mapping concepts. Each change is a previewed commit through
the editors' write path, with their session branches, undo history and access checks, and
a refused or stale write is explained in the preview. On a phone the edit bar sits at the
bottom of the screen. A 403 in any editor's preview now names the dataset and graph that
the caller can read but not write.

The web UI has an ontology browser (spec U12, roadmap item 616). `/ui/browse` gives each
entity of a dataset's ontologies and thesauri a read-only page with its label, short form,
IRI, definition and sources, synonyms by kind, notes, SKOS labels by language,
cross-references, an infobox, a lineage tree with a graph view on the Explore canvas, its
axioms as linked Manchester prose, what links here, its use in other datasets and
downloads in Turtle, RDF/XML, OWL functional syntax and JSON-LD. Each ontology gets a
landing page with its header, counts, top classes and search, and the top bar's search
now opens these pages for every kind of entity, where it opened the editors and Explore
before. Two routes serve the pages and read the store's indexes around one entity
instead of the whole ontology. `GET /$/ontology/{ds}/hierarchy` answers one level of a
class, property or concept hierarchy with child counts and, on request, the ancestors,
and `GET /$/ontology/{ds}/term` answers an entity's statements, axioms, mentions,
incoming statements and the names of every IRI it uses, or a download with `format=`.
The Rust library, the wire dispatcher and the ontology handles of Python, Node.js and
the JVM call them as `hierarchy` and `term`.

The web UI has one app shell and design system (roadmap item 632). A top bar on every
page holds the dataset switcher and a search of the open dataset's entities through
`GET /$/ontology/{ds}/search`, which `Ctrl+K`, `Cmd+K` and `/` focus, and the pages sit
in a rail that shows labels from 1200 pixels, icons below that and a drawer from 760
pixels down, where the search expands over the bar. The search is the launcher that
the command palette of item 631 extends. Light and dark tokens for colour, type,
spacing, control heights, radii and shadows replace one-off styles, every text colour
meets WCAG AA contrast, and the pages share panels, buttons, count badges, tables, form
rows and list and detail panes of equal height. The Ontology and Thesaurus pages lose
their own dataset menus to the top bar, their graph, branch and language choices move
to a row under the title, the query page's branch, state, history and row limit fold
behind an Options button on a phone, and the ontology editor's trees show labels on
ontologies larger than the 50,000 axioms it lists, such as the Gene Ontology.

The web UI's pages follow one layout after a design review (roadmap item 633). The top
bar's search sits in the middle of the viewport, and on Explore it is also the resource
finder that Explore's own search field was, with its Open and Ask rows. Every page starts
at the gutter, the Query and Explore toolbars keep one row with the run and clear actions
at their end, Explore's graph tools keep their icons beside the details panel, and the
Query page's branch, state, history, row limit and inferences sit
behind **Options** at every width, whose button names what differs from the defaults.
Every control shows a focus ring that differs from its unfocused look, which a design
check walks with Tab on every page.
Panels side by side end on the same line, counts use one chip, two to four choices use
one segmented control, the Server page shows its uptime and version once, and the dataset
page's branch and past-state choices share one row under the title. On a phone, dialogs
dock at the bottom of the screen as sheets, toolbar and page-head buttons keep their icons,
and the dataset settings and branch review pages no longer scroll sideways.

The web UI separates reading from authoring (roadmap item 633). Browse is the reader with
its edit mode, and a new **Workbench** group in the rail holds the Ontology and Thesaurus
editors at `/ui/workbench/ontology` and `/ui/workbench/thesaurus`, which replace
`/ui/ontology` and `/ui/thesaurus` without redirects. The rail shows the Workbench only to
callers who may write the open dataset. Admin's Server, Backups and Tokens pages moved to
`/ui/admin/server`, `/ui/admin/backups` and `/ui/admin/tokens`, and the embedding map moved
to `/ui/similar/map`, under the Admin and Similar groups. A page has at most one row of tabs.
The editors' entity kinds and the thesaurus's concepts and collections are selects, and an
entity's views are a segmented control. The Ontology editor gains a **History** tab and the
Thesaurus editor **History** and **Validation** tabs, where each commit opens as a change
set named by labels. A term page links to its editor and to similar terms in the dataset's
vector index, and an editor's entity panel and Explore's details panel link to the term's
page. A data table pins its actions to the right edge when it scrolls, and on a phone shows
each row as a card. The editors' trees indent less below the fourth level, keep the
ancestors of the first visible row at the top as the tree scrolls, show the selected
entity's path above its panel, and give labels the room before short forms.
A level with more than 1,000 children now says so and shows the rest with **Show more**,
where it showed only the first 1,000 before. A Browse term page is a row of counts under its
header and cards for its definition, axioms, hierarchy and references beside cards for its
metadata and downloads, in two columns that balance their heights. The hierarchy card
scrolls on its own, draws the graph in place of the tree, and on a phone opens on
request. Pages with a side column, Browse and a dataset's page, share one side column
width.

The Browse term page and the page heads of the web UI changed again in the second stage of
that review (roadmap item 633). The Definition card leads with every definition,
description, comment and scope note, grouped under a heading that names the kind and the
predicate, and an **Axioms** card shows the term's frame in Manchester syntax with the
inferences of a classification that a **Classify** button runs. SKOS concepts get no
Axioms card. Every page's title shares a row with its buttons, and buttons that do not fit
fold into a **More** menu. A page's counts are one row of chips, on Browse and on a
dataset's overview. The landing search spans the content. Edit previews and the history
tabs show each change as one block for a subject, named by its label, with the N-Quads one
tab away. Memory's facts are cards that show their source, quote, confidence and review
status, a fact's history is a timeline that pairs each superseded value with its
replacement, the Memory page heads its overview with counts and lists activity as a
timeline, and a dataset's Communities tab can draw the hierarchy as a treemap. The top
bar's dataset follows a dataset's own page, and choosing another dataset there opens that
dataset's page. The ontology editor's asserted and inferred class trees share their pane
in equal columns, where the asserted tree had been squeezed to a sliver. Every screenshot
in `docs/images` was taken again.

Ontologies and thesauri have a typo-tolerant entity search for typeahead (spec U12,
roadmap item 616). `GET /$/ontology/{ds}/search?q=` matches the labels, synonyms, short
forms and definitions of OWL, RDFS and SKOS entities in any language, with up to two
edits in longer words, and ranks exact labels, label prefixes, synonyms and short forms,
word matches, matches with edits and definitions in that order. Each result carries the
matched field, text and highlight, the preferred label and the entity's kinds. The
ontology handles of Python, Node.js and the JVM call it as `search`. Each branch keeps
the index in memory and applies later commits at its next search, about 292 MiB
resident for ChEBI lite.

Editing forms edit nested blank-node children, SHACL 1.2 lists and `sh:or` or `sh:xone`
value alternatives (spec U02, roadmap item 21). `GET /$/forms/{ds}?nested=true` returns
the children that `sh:node` fields reach and the empty forms of new ones, and check and
save bodies take `nested` node changes and `list` field changes, which commit with the
root's changes in one guarded update. The save rechecks every child's anchor under the
writer lock and answers a conflict on the parent field when a child is gone. Removing a
child deletes its triples when nothing else refers to it. The browser shows nested forms
with **Add**, an ordered list editor and a **Kind of** select for alternatives, and the
Rust library and Python's `ds.forms.model(…, nested=True)` expose the same model. Change
bodies now accept blank node terms, a conflict on a child's field carries the child's
`node`, and a form model's values carry a list's `items`.

The web UI has a SKOS and SKOS-XL thesaurus editor, the **Thesaurus** page (spec U12,
roadmap item 457). It shows the concept tree of a scheme one level at a time with its
polyhierarchy, searches labels in any language, and edits multilingual and SKOS-XL
labels, broader, narrower, related and mapping links, collections and ordered collections,
and notes, each as a previewed commit with `If-Match`. Dragging a concept moves it under
another or adds a broader concept. The page shares the ontology editor's session branches,
undo by revert and live refresh. The built-in SKOS shapes check the integrity conditions
of the SKOS Reference, S9, S13, S14, S27, S37 and S46 with S51, S52 and S58 of SKOS-XL.
`GET /$/skos/shapes` serves them, forms read them with `shapes=skos`, and the Rust library
exposes them as `sparkles::skos`, so a write guard can enforce them. The ontology editor's
commit messages in other scripts are now sent percent-encoded as UTF-8 instead of failing.

The web UI has an ontology editor, the **Ontology** page (spec U12, roadmap item 457). It
shows trees of classes, object, data and annotation properties and individuals, an entity
frame with its axioms in Manchester syntax, an annotation editor with language tags and
annotations of axioms, a header editor, an axiom-level usage view and the EL classifier's
inferred class tree beside the asserted one. It creates entities with IRIs from a
per-dataset IRI policy, renames and deletes them, and previews every edit as a dry run
before committing it with `If-Match`. **Start session** edits on a branch of its own, an
undo stack undoes and redoes commits by reverting them, and the change feed reloads the
views after another writer's commit. For the editor, the `/$/ontology/{ds}` routes take `?branch=` and
the `/{ds}@{branch}` form, `DELETE /$/ontology/{ds}/entity` removes an entity with its
axioms, edits accept axioms in functional-style syntax over HTTP, and an edit's answer
lists the axioms it added and removed as `addedAxioms` and `removedAxioms` in every
surface that answers the edit body. The OpenAPI description of an edit's `add` and
`remove` takes functional-style strings beside the JSON form.

The ontology editor has a **DL Query** tab (spec U12, roadmap item 457). It answers a
class expression in Manchester syntax with its equivalent classes, direct and inferred
superclasses and subclasses, and instances, as Protégé's DL Query does. Inside OWL 2 EL
the dataset's kept EL classification answers the query incrementally and is left as it
was, and outside EL the OWL 2 RL rules answer it by demand reasoning. Every answer says
which reasoning gave it, whether it is complete and which axioms lie outside the
profile. `ds.ontology().dl_query()`, `POST /$/ontology/{ds}/dl-query` and the Python,
Node.js and JVM bindings' `dl_query` or `dlQuery` run it.

The ontology editor's add fields take Manchester syntax with completion of entity names
and labels, and an axiom field takes whole axioms (roadmap item 608). The new reader,
`sparkles_owl::manchester`, reads class expressions, data ranges, individuals, literals
and one-line axioms against an ontology's prefixes, local names and labels. A name that
several entities share is an error that lists them, and every error carries its span.
`POST /$/ontology/{ds}/parse` and the bindings' `parse` read text with the caller's
grants. The editor's Manchester rendering now quotes labels that hold a space or a
keyword, such as `'teaching assistant'`, so it reads back as the same expression. The
entity-kind tabs, DL Query and Header share one strip that wraps in a narrow window
instead of cutting off a label.

An OWL 2 EL classifier computes the inferred class hierarchy and the unsatisfiable
classes of an ontology (spec F24, roadmap item 580). `sparkles_owl::classify` follows
ELK's consequence-based calculus on several threads, keeps its state so that a run after
added or removed axioms saturates again only what they reach, and reports the axioms it
leaves out as outside OWL 2 EL or uses only in part. `ds.ontology().classify()`,
`POST /$/ontology/{ds}/classify`, `sparkles ontology classify` and the Python, Node.js
and JVM bindings run it. A run can write the taxonomy to a named graph in one commit with
PROV-O provenance on the graph's header, and the dataset keeps its last classification
so that the next one is incremental.

The OWL 2 EL classifier's taxonomies equal those of ELK 0.6.0 on GO, ChEBI lite and the
298 ontologies of the ORE 2015 EL classification sample, and those of HermiT 1.4.5.519 on
the 36 ORE ontologies with individuals (roadmap item 591). `scripts/elk-compare/elk.sh`
runs ELK or HermiT through the OWL API from pinned Maven Central jars, and the EL
classification report gives times and memory beside ELK's on the benchmark host.

The OWL 2 EL classifier covers OWL 2 EL (roadmap items 587 and 605). It reasons
with individuals in class expressions and assertions, ranges that meet them, the
datatypes, literals and data ranges of the profile, functional data properties, data
property ranges, datatype definitions, keys, negative property assertions and the top
and bottom properties, with the rules of EL++. A class whose instances reach an
individual through a context that holds only where the class has an instance is
classified again in a copy-on-write world of its own. The classifier no longer reports
these axioms as used in part, and it reports only literals and datatypes it cannot
compare and property chains through the top object property. On 400 random OWL 2 EL
ontologies its subsumptions equal HermiT 1.4.5.519's, and its taxonomies of GO, ChEBI
lite and the ORE 2015 EL sample are unchanged. An incremental run after a change to an
axiom with an individual or a key now saturates everything again, as one after a change
to a data axiom already did.

The classifier takes Horn axioms outside OWL 2 EL in ontologies without individuals
(roadmap item 603), with Kazakov's consequence-based rules for Horn-SHIQ. It covers
inverse properties, universal restrictions, at-most-one and at-least restrictions,
functional and inverse-functional properties, self restrictions, disjoint, asymmetric
and irreflexive properties and transitive properties and chains through automata, and
creates contexts for the conjunctions that universal and at-most restrictions need.
`Stats` reports the tier of rules a run needed, the axioms outside OWL 2 EL it took and
the conjunctions it created. GO's taxonomy now has the 14 subsumptions that its inverse
properties entail, as Konclude's does, and GO classifies 12% slower on one thread on the
benchmark host than with the EL rules alone. `sparkles ontology reason` and `reduce` with
`--reasoner ELK`, and the
library's `ClassifyRequest::el_only` and `Limits::el_only`, classify by the OWL 2 EL
rules alone, as ELK does, so the ROBOT-compatible outputs equal ROBOT's with ELK. Without
`--reasoner` they take the Horn axioms too. The functional-syntax reader can pass over SWRL rules and count them
with `ofn_read::Options::skip_rules`, and refuses them otherwise as before. A run with
the Horn rules has a memory budget of 64 times its index and axioms, at least 1 GiB, and
one that passes it classifies again by the EL rules alone and sets
`Stats::horn_over_budget`. Two Uberon-based ORE 2015 ontologies that ran out of memory
now classify with the Horn rules in 4.0 and 2.2 s on one thread on the benchmark host.

The classifier takes axioms that need case analysis in ALCHI ontologies without
individuals or data properties (roadmap item 603), with the consequence-based calculus of
Bate, Motik, Cuenca Grau, Tena Cucala, Simančík and Horrocks. It covers unions,
complements and universal restrictions in every position with inverse properties,
property hierarchies, transitive properties and chains, and tests the named subsumers
that its clauses leave open in contexts of their own. `Limits::expansion` chooses the
cautious or the eager successor strategy. `Limits::partial` makes such a run that its
deadline, cancellation or memory budget stops return the subsumptions it proved, and
`Classification` gains `complete`, `incomplete` and `consistency` to say what the answer
leaves open. `Stats` counts the clauses, the contexts that held them, the stored clauses
and the subsumer tests, and `Stats::dl_over_budget` says a run passed the shared memory
budget and classified again by the Horn rules. The taxonomies of the ORE 2015 EL sample,
GO and ChEBI lite are unchanged.

The OWL 2 ontology handle reaches the bindings. Python's `Dataset.ontology`, Node.js's
`dataset.ontology` and the JVM's `DatasetGraphSparkles.ontology()` read summaries and
axioms, check profiles, edit axioms, remove entities and diff commits in the JSON forms
of the `/$/ontology` routes. Python adds `Axiom`, a frozen axiom with structural
equality, and Node.js lists axioms as an async iterable in batches.
`SparklesOnt.model` runs Jena's `jena-ontapi` over a Sparkles graph that one native read
copies into memory, with writes sent to the graph in the caller's transaction, and
programs that call it add `jena-ontapi`. A read with `inferences` includes the
materialized inferences and says whether they are stale. A materialization under
`owl-rl` warns about input axioms outside OWL 2 RL and about axioms whose rules the rule
set covers only up to a size (spec F21 Phase 2).

Sparkles reads the OWL 2 functional-style syntax. A `.ofn` file, or a body sent as
`text/owl-functional`, loads as the triples its axioms map to, through `sparkles load`,
`sparkles ontology check FILE`, the file loaders of the library and the bindings,
SPARQL `LOAD`, Graph Store writes and uploads. `GET /$/ontology/{ds}/diff` lists the
axioms that differ between two commits, with the assertions that the changed triples
carry when asked. The MCP tool `ontology_axioms` lists axioms, and on a server that
allows updates adds and removes them with previews, `ifHead` and PROV-O provenance
written as axiom annotations (spec F21 Phase 3).

The ontology handle answers entity accessors (roadmap item 540). Rust's read ontology
lists entities by kind and answers the superclasses, subclasses, equivalent and disjoint
classes of a class, the domains, ranges, hierarchy and characteristics of a property and
the types of an individual, and the open handle streams the instances of a class and an
individual's assertions from the store. `ds.ontology().graph(iri)` builds a read and
takes a closure that edits in one commit. `GET /$/ontology/{ds}/entities` and
`GET /$/ontology/{ds}/entity` serve the accessors, as `entities` and `entity` do in
Python, Node.js and on the JVM. Python's `sparkles.owl` and Node.js's `owl` namespace
build axioms with typed constructors named after their functional-style forms.

The OWL 2 DL check, and so every profile report, checks literals. A literal of a
datatype in the OWL 2 datatype map needs a lexical form of that datatype, a datatype
restriction needs facets and values that its datatype supports, and a datatype that a
datatype definition introduces types no literal and takes no restriction. An ontology
with an ill-typed literal, such as `"300"^^xsd:byte`, that conformed before now fails
the check (roadmap item 541).

The reasoner can keep witnesses for each fact of a materialization, the sets of input
quads from which the rules derive it, with the provenance algebra of incremental views.
`ReasonOptions::witnesses` sets the bound per fact, and `Cache::witnesses` and
`Cache::witness_dependents` read them from the closure kept in memory. Incremental runs
maintain them, deletions included, and a fact whose minimal supports fit the bound keeps
exactly those supports. They are off by default, and protections that show inferences
by their support will turn them on (spec F18 §7.1). Keeping them costs memory and time,
574 MiB and ten times the materialization time for LUBM with 10 universities under RDFS.

The server keeps a resource catalog of versioned sources, vocabularies and datasets
under `/$/resources`, for server administrators. A version never changes once it is
added, and its imports and graph sources pin versions that exist. Licences are SPDX
expressions in four classes, obligations propagate through references to each graph of
a dataset version, and `GET /$/resources/{id}/notice` writes the NOTICE. The licence
gate of `serve --license-policy` warns by default and refuses only under `enforce`, and
the export routes do not consult it yet. Restricted terms need a recorded acceptance. A
vocabulary owns its namespaces, its header can be compared with the catalog, and
`POST /$/resources/{id}/install/{ds}` installs its prefixes. The catalog is described in
DCAT 3 with PROV-O, SPDX, VANN and VoID. Nothing is fetched, and the source store,
loading and mirrors remain under item 458.

### Performance gates

The W3C SPARQL 1.0, 1.1 and 1.2 query evaluation suites, Jena's CDT and property
function tests and Oxigraph's GeoSPARQL tests run with `execution=streaming` in
`mise run test` and alone in `mise run test:w3c:streaming`, which reports the queries
that fall back to eager execution. `scripts/bench-gate.py` writes versioned gate records
and compares a candidate's record with a recorded baseline.

`mise run bench:executors` runs the 31 synthetic queries with eager and streaming
execution at 1.05M and 10.5M triples, with 12 threads and with one, checks that both
modes agree and records a forge baseline for the unified executor.

`mise run bench:reasoning-latency` times derivation on demand and RDFS on read against
materialized inferences on the 14 LUBM queries and checks every answer. Its forge
baseline shows OWL RL derivation on demand taking about two seconds per query at 10
universities.

`mise run bench:incr` runs the incremental-view benchmarks in five processes, checks each
view's rows against its query and records a forge baseline.

`mise run bench:insn` counts the instructions of vocabulary scans and WAL replay with the
CPU's performance counters, checks every result and records a forge baseline.

### Changed

The reasoner's derived facts live in a columnar tier (roadmap item 835). A fact's
subject, object and predicate are one row of 24 bytes by fact id, each predicate keeps its
ids in order, and each predicate's facts are sorted twice, by subject and by object, in
runs with fence keys that a probe searches before it reads the keys of at most eight
facts. A merge sorts its ids into each order as 16-byte entries, by digits when the batch
is large and the pool has at most three threads, appends one run per order and compacts
the older runs, and a relation with a quarter of its facts dead is rebuilt. A fact costs
38 bytes in the tier beside its slot in the triple index, and OWL2Bench with 5
universities measured 52 bytes per derived fact with the index, where the rows, hash
lists and tables the tier replaces cost about 135 bytes.
Full and incremental runs derive the same closures with the same fact ids as before.

The closure operators merge their pairs into the derived tier in batches of four million
(item 865). The step that closes a relation held every pair of the closure, with the
merge's tables and buffers for all of them, beside the tier until the closure was
complete, and on OWL2Bench with 5 universities that step, which emits 52 million pairs,
set the run's peak. A batch now enters the tier's columns and triple index as soon as it
is full, and the predicate's new facts are sorted into its orders once at the end, so the
facts keep the ids one merge of the whole closure gave them. The reasoner's peak heap on
that run fell from 199 to 72 bytes per derived fact, or 87 with the digit sort's second
buffer. The tier's merges are faster than the hash lists were.

Full materialization with the derived tier takes the time of the build before it (item
866). A scan probes its candidates' heads in the triple index in groups of 16 when the
rest of the rule's plan only checks them, so the cache misses of the probes overlap,
where one candidate's work had grown past the core's reorder window and each probe waited
alone. A scan goes back to one candidate at a time when a group's probes go unused. A
run's probe searches a coarse fence first, and each order counts the distinct keys of its
facts exactly, whatever runs hold them, where the sum over runs had changed a join order
in the third iteration of OWL2Bench(5). On atlas, OWL2Bench(5) takes 101 to 105 s against
102 to 107 s before the tier at one thread and 50 to 53 s against 51 to 54 s at 20
threads, and LUBM(100) takes 37.5 to 38.0 s against 37.3 to 37.8 s and 16.1 to 16.7 s
against 16.5 to 17.1 s. LUBM(100) at one thread is 0.5% slower, and its incremental
insertion and deletion about 2% slower (item 938).

Rule bodies are ordered from sampled bindings (item 939). The greedy planner estimates an
atom whose predicate or class the rule binds from averages, and in `prp-key` it joined a
keyed class with itself before it read a key value. The planner now keeps up to 16
bindings of the steps placed so far, counts each atom's candidates under them, and takes
the sampled order when it is at least twice as cheap. On atlas the rules of OWL2Bench(5)
take 29.9 s against 51.6 to 51.8 s at one thread and 9.5 to 9.7 s against 12.5 to 12.8 s
at 20 threads, its materialization takes 80.6 to 80.8 s against 102.5 to 102.8 s and 42.5
to 42.7 s against 45.5 to 49.2 s, and the rules of OWL2Bench(1) take 662 to 696 ms
against 976 to 988 ms. The planner changes no plan of LUBM. The rules of LUBM(10) take
4 ms longer at one thread, 0.4%, by the median of seven paired runs, which is attributed
to planning (item 945), and LUBM(100) shows no clear difference. A run derives the same facts with either planner, in another
order, and setting `ReasonOptions::sampled_planning` to `false` keeps the greedy orders.
Rules in which a builtin binds a variable that an atom also holds, and every rule while
the derived tier holds a dead fact after a deletion, keep the greedy orders (item 944). The planner of item 487,
which ordered bodies from statistics, stays unadopted.

The reasoner's incremental maintenance runs on the fixed-point operator of incremental
views (roadmap item 837). An update is one pass of the operator in a new exact mode, which
keeps no derivation records, with the reasoner's derived tier as the operator's store and
its backward search and semi-naive insertion as the program's methods. The operator takes
facts in batches, reserves every buffer through its store before it grows, and reports
its change as weighted facts. `ReasonOptions::inferred_change` reports the change that an
incremental run commits to the inferred graph. `Program::new_store` moved to a
`NewStore` trait, and `FactStore::clear` returns a result.

RDFS undos and repeated changes over a kept closure take about the time they took when
the closure also held the explicit facts (item 113). An incremental run of the reasoner read the
commits since its last run through the commit diff, which started up to a mebibyte before
the commit in the generation's log, turned every changed quad into terms and looked the
terms up again. The index of a generation's log now holds the ends of its newest 64
commits, the new `Store::changed_ids` gives the net changes of some graphs up to a
snapshot as quads of that snapshot's ids, and an incremental run reads its changes
through it when the log holds them. A run also keeps its parsed rules, with the check
that they can be maintained incrementally, by the digest of the rule text. The kept sets
stay with the process, at most eight sets and 4 MiB by an estimate of their parsed size. On atlas, on
LUBM-style data with 100 universities, RDFS undos and repeated changes of 100 to 10,000
triples take 0.85 to 1.08 times their time with the larger closure at one thread, where
they took 1.12 to 1.42 times. OWL 2 RL changes still take 1.2 to 2.3 times at one thread
(item 941), and the first change of a part of the data still takes about three times as long as its
undo for 100 RDFS triples (item 942). `examples/lubm.rs` of the reasoner has a `churn` measurement of many
changes over one kept closure, its `keep` and `churn` run on a reasoning pool as a
server's runs do, and the trace event `sparkles_reasoner::timing` gives the time of each
phase of a run.

Notification channels deliver independently (item 46). Each channel has its own queue
and delivery thread, so a webhook or ntfy server that hangs or fails delays only its own
deliveries. A channel's queue holds its share of 1,000 deliveries, at least 50, and a
delivery beyond it ends `dropped` for that channel alone. The `notifications` kind holds
at most 32 channels. `GET /$/notifications` reports each channel's `queued`, `inFlight`
and `queueCapacity`, and the gauges `sparkles_notifications_channel_queued` and
`sparkles_notifications_channel_queue_capacity` show them per channel.

The web UI's Browse term page has a new layout (roadmap item 734). A right rail of cards holds
Metadata, with the cross-references as Identifiers by database above the downloads, and then
Hierarchy, whose place no longer changes between Tree and Graph. The graph in the rail shows the
parents and first children, and **Expand** opens the whole neighbourhood in a dialog. A rail taller
than the window sticks by its bottom edge. The main column has lost its cards and its Definition
heading. One text leads under the counts, and the other definitions, descriptions, comments and
notes wait behind one disclosure per kind, with the property as a chip at the end of each value.
A `schema:description` can now lead the page. Logical definition, Synonyms, Labels, Axioms, See
also, Mappings, What links here and In other datasets are sections on the page background with
headings of one size, and In other datasets no longer shows on a server with no other dataset. It
also waits for the dataset list, where a page opened directly could say there was none. The counts under the title are one line of text links that leave out zeros, a term
with no text no longer says so, a concept's labels are rows by kind in place of a table with hidden labels behind their toggle, identifiers say the best name the page has for them with the exact value as their title, typed literals show their value with a datatype chip, and a phone
shows Metadata and Hierarchy before Axioms.

Release builds compile `sparkles-owl` as one codegen unit, and each rule set of the EL
classifier's saturation has a worker that inlines its own activation (roadmap items 711
and 715). Code that EL runs never reach no longer moves their time. On one thread on
forge `ore_ont_3836` classifies in 0.97 of the time of the build before, `ore_ont_13482`
in 0.96, ChEBI lite in 0.98 and GO in 0.99, with the same taxonomies. The crate takes 25
to 27 s to compile in a release build instead of 9 to 12 s on atlas, and a release build
of the server takes the same time, since its dependents start from the crate's metadata.

The EL classifier starts its helper threads once the first thread has worked for 0.5 ms,
or at once for a run of 4,096 roots, and runs the parallel steps of its normalization on
one thread below 4,096 axioms (roadmap item 709). Cold runs of 12 small ORE 2015 DL
files take 0.74 of the time of the build before on four threads on forge and 0.68 on
eight, with the same taxonomies. Warm runs of five of them take about 0.5 ms longer on
eight threads, which roadmap item 720 follows, and ChEBI lite and `ore_ont_13482`
classify 1.0 to 1.6% slower on one thread from code layout, item 722.

A classification on several threads that has already started helper threads in its
process starts them, for a saturation of fewer than 4,096 roots, after as long as its
first worker took to start them the last time, between 20 and 500 us, instead of after
0.5 ms (roadmap item 720). Later threads start much faster than a process's first ones.
Warm runs on eight threads on atlas of five small ORE 2015 DL files whose saturation takes
1.8 to 4 ms take 0.04 to 0.21 ms longer than before item 709, where they had been 0.4
to 0.6 ms longer, and cold runs keep item 709's gain. Warm runs of the smallest files
take 0.01 to 0.05 ms longer, item 819.

A congested EL saturation on one thread sends through its outbox, so that its deliveries
drop the messages their contexts hold (roadmap item 721). The one-thread run of
`ore_ont_8737` peaks at 5.9 instead of 9.3 GiB on atlas and takes 90.7 instead of 95.8 s,
with the same taxonomy. Its time on four threads, 28 s against Konclude's 11 s, is item
818. The one-thread times of five larger files move by up to 2% with the code's layout,
and the new build is 0.6% faster to 0.9% slower than the one before on them, item
722.

A context of the EL saturation sends the products of its backward links with its forward
links and propagations once its to-do list is empty, in one run per source or target, and
the outbox sorts these runs rather than its messages, while a congested delivery drops every
kind of conclusion the context holds, forward links included, for roadmap item 818. On atlas
the saturation of `ore_ont_8737`, a transitive closure of 2.5 million existential
restrictions, takes 13.5 s on four threads instead of 25.2 s, 9.0 s on twelve instead of
18.5 s and 45.0 s on one instead of 83.0 s, and peaks at 5.1 instead of 6.9 GiB on four
threads, with the same taxonomies on 300 files. Konclude 0.7.0 classifies it on atlas in 9.5 to 9.7 s at 6.7 GiB with any number
of workers. GO and ore_ont_3836 are unchanged, ChEBI lite is 1.9% slower on one thread
and slower in half of its twelve-thread rounds, and ore_ont_13482 3% slower on one and
four threads, item 890.

A congested EL saturation drops the subsumptions and backward links it delivers to a
context that already holds them (roadmap item 695). The peak resident set of
`ore_ont_8737`, with 2.5 million existential restrictions, falls from 10.5 to 7.5 GiB on
four threads on atlas and its time from 32.3 to 29.0 s. A run on one thread still peaks at 9.4
GiB, item 721.

The planner estimates more joins from statistics of how predicates occur together (spec
X15, roadmap item 454). A bulk load or compaction keeps 32,768 subject characteristic sets
instead of 10,000 and counts the subjects outside them as a remainder, so a star whose
predicates the kept sets cover poorly is estimated from the sets too. It also counts the
characteristic sets of nodes over both directions, which estimate joins on an object and
the links of chains. A join on several keys divides by the key tuples of the larger side,
with exponential back-off between the largest count and the product of the counts, and a
key sample that finds no rows is no longer taken as an empty join. Over the join nodes of
the recorded plans, the geometric mean of the q-error falls from 8.80 to 3.98 on WatDiv
at scale 100, from 4.84 to 1.96 on an 8.2M-triple DBpedia slice and from 3.52 to 1.81
on LUBM(10), and answers are unchanged. The switches are `set_remainders`, `node_sets` and
`key_backoff`. The statistics grow `stats.json`, from 5.0 MB to 44.3 MB on the DBpedia
slice, and the node pass adds about 0.2 s to a WatDiv load and 0.7 s to the DBpedia
load. On atlas, opening the DBpedia slice takes 0.30 s instead of 0.07 s and the server
holds 214 MB instead of 133 MB once ready. The node pass keeps the same sets at any
thread count. On forge, WatDiv's `C` queries run 2.2 to 4.9 times as fast, BSBM BI
`q1-3` 4.4 times and LUBM `q2` 2.0 times. WatDiv `S4-2` and `S4-4` take 1.6 times as long
after a plan change, and planning takes 1 to 90 microseconds longer on short queries and
WatDiv `F4`.

A classification with the Horn rules costs less (roadmap item 693). A run composes only
the property chains that a negative existential restriction kept on composed links
needs, and unfolds every other such restriction over a property that chains reach by its
automaton, so that conjunction contexts no longer compose Uberon's parthood chains
again. A context merges every successor that an at-most restriction counts in one step,
and the rule for a successor passes over fillers that no rule reads. On the benchmark
host GO classifies in 306 ms on one thread against 320 ms before and 274 ms with the EL
rules alone, with a peak resident set of 223 MiB against 248 MiB. ore_ont_9663 and
ore_ont_14817 of the ORE 2015 DL sample finish with the Horn rules in 4.0 and 2.2 s on
one thread, where they passed the memory budget after 20.4 and 9.8 s and fell back to
the EL rules, and ore_ont_9855 classifies in 1.5 s against 4.4 s. The taxonomies
measured are unchanged except those of the two Uberon files, which gain the subsumptions
that the Horn rules give. The EL rules classify `ore_ont_3836` 7% slower on one thread,
from code layout in the index stage, which roadmap item 711 follows.

`sparkles ontology classify FILE` and `sparkles ontology check FILE` read a file of one
graph into memory without a store and give the answers that a store of the loaded file
gives (spec F24, roadmap item 649). RDF/XML, Turtle, N-Triples and functional-style
documents parse on several threads, the last cut at its axioms and RDF/XML between the
top-level elements of `rdf:RDF`. A file that holds named graphs, a strict read of a
functional-style document, a file that fails to parse and a file whose answer only a
store reproduces still go through a store in memory. On the benchmark host ChEBI lite
classifies from its functional-style file in 1.13 s against 3.36 s and from RDF/XML in
5.9 s against 8.2 s, GO in 0.25 s and 2.8 s, at a lower peak resident set, and the
outputs are byte for byte the same. The EL taxonomy sorts its classes, builds its nodes
and finds a class's node on several threads, with the same taxonomy on every thread
count, which takes the taxonomy stage of `ore_ont_868` from 372 to 249 ms on eight
threads (roadmap item 646). `sparkles_owl::read::Ontology::from_axioms` builds an open
ontology from axioms, and the reverse mapping sorts annotation subjects without making
their text again for each comparison.

The OWL 2 EL classifier normalizes large ontologies on several threads and scales its
saturation on ChEBI lite (spec F24, roadmap items 644, 645, 648 and 665). Chunks of the
axioms normalize in parallel and merge in order, so every thread count gives the ids
and taxonomy of one thread, and each IRI is hashed and held once. Saturation workers
deliver their messages in batches grouped by destination, share the contexts that a
long activation wakes and count pending work without a shared counter per context.
Small contexts keep their subsumers in lists, and ontologies without individuals run
the rules without their checks. On forge on eight threads ChEBI lite classifies in
393 ms against 912 ms, `ore_ont_868` in 599 ms against 862 ms, `ore_ont_13482` in
368 ms against 588 ms and GO in 77 ms against 88 ms, and GO takes 279 ms against 288 ms
on one thread. The chunks of a parallel normalization count against the memory budget
and the pool, and a run whose chunks would pass the budget normalizes on one thread.
They hold the names they meet until the merge, and the outboxes hold up to 4,096
messages per worker, which raises ChEBI lite's peak resident set on eight threads from
911 to 988 MiB, while the ORE ontologies' falls.

The OWL 2 EL classifier classifies GO, ChEBI lite and the largest ORE 2015 EL ontologies 2.5 to 13.3 times as fast as ELK 0.6.0 on forge on one and eight threads, where ELK had been faster on ChEBI lite on eight threads and on the ORE ontologies of a million classes (roadmap items 602 and 592). A
`Saturation` reads the caller's axioms in place, so the dataset's kept classification
shares the open ontology's axioms instead of copying them. The profile check and the
taxonomy run on several threads and give the same taxonomy for every thread count, the
index keeps one record per expression in flat arrays, and saturation workers take roots
in rounds from a shared cursor and batch their shared counters. The memory estimate now
counts the taxonomy and its links and comes within 14% of a counted peak heap, and
`Stats::peak_memory` gives the peak. `el_classify` uses the server's mimalloc allocator,
reads the axioms in place unless `--owned` is given and counts the heap with `--heap`.

Ask's draft rules tell the model to select only the variables that answer the question,
without label, predicate or helper columns unless the question asks for them, and never
to add a variable only to fill the draft's `graph` member. Over three runs of 51
QALD-9-plus validation questions the mean strict score rose from 27.0 to 28.7 with Haiku
5.5 and from 29.0 to 29.7 with GPT-6 Luna, and answers with columns beyond the gold's
fell from 27 to 8 and from 59 to 10 over the three runs. On 150 held-out QALD-9-plus
questions Haiku answers 102 and Luna 101, within the noise of GPT-6.1 Sol and short of
70%, and no model moved beyond the noise of its run with the earlier build.

Ask declares the well-known vocabulary prefixes that a draft uses without declaring,
such as `dbo` and `dbr`, before the check, unless the query or the dataset defines them.
A draft that used one of them failed the check with a syntax error and needed a repair.

Eager queries now count against their memory budget the query state that only cursors
counted before. The decoded value cache, which holds at most 64 MiB or an eighth of the
budget, the decoding of dictionary keys, the terms that expressions compute, the memos of
blank nodes, callback terms, geometries and EXISTS, retained scratch and the programs of
regular expressions are charged in both execution modes. An eager query close to its
memory budget can therefore fail with the memory budget where it used to answer. Regular
expressions no longer stay in a process-wide cache of up to 1,000 programs with their
search caches. Their compiled programs are kept in a table of at most 64 programs and 16
MiB, each query charges the bounded search caches it uses, and the workers' warm caches
of a kept program wait in the table for the next query, up to another 16 MiB. A cursor's
account reserves from the query pool in steps of 64 KiB and can hold about 1 MiB of the
pool above its live bytes, and cursors keep their decoded values across batches (spec X14
stage 4). Per-value reuse in BIND and FILTER, ORDER BY keys, top k and the pre-decode of
FILTER, BIND and ORDER BY columns choose their algorithms by the size of their input in
both execution modes, so an eager table of up to 16,384 rows runs them as a cursor batch
does, and an eager top-k scan reads its pieces in morsels into one heap.

Short queries no longer pay the fixed costs that the charged query state added to every
request (spec X14, roadmap items 679 and 681). A query makes its regular-expression map
and the 64 shards of its value cache only when it uses them, so a query without patterns
neither replaces nor frees a map, and FILTER, BIND and ORDER BY skip the checks of their
larger-input paths on a few rows. A small sort's key column takes its payload charge a step
of at most 64 KiB ahead, exactly when the step is refused, instead of once per row. The
whole request of `count-all`, `distinct-obj` and `path-plus` now takes fewer instructions
than before the charged query state, and `types-grouped` about 1,200 more. With one thread
`star-lookup` runs 1.9% longer than before stage 4, since the build places the index join's
unchanged search loop 16 bytes into its cache line, and roadmap item 696 follows the
alignment of the join loops. A sort of more
than 4,096 distinct dictionary terms decodes them in one parallel pass that admits each
value before it builds it, and a large sorted key column is freed on the pool, which takes
eager `order-by-full` at 1.05M triples with 12 threads from 13.1 ms to 8.9 ms on the
benchmark host. Each decoding piece and each key column can hold up to one step of
charged memory above its values until the sort ends.

`sparkles ask` takes its question argument as optional, since `--questions FILE` reads
questions from a batch file instead. A command line that passes a question parses and
behaves as before, and one that gives neither a question nor `--questions` is refused.

The count and filter reads that visit index blocks in parallel now merge uncompacted
commits into the blocks they change, instead of reading the whole range in order. On forge,
`two-hop-count` on a store with 5,000 uncompacted commits went from 8.2 to 6.2 ms at 1.05M
and from 35.8 to 21.6 ms at 10.5M. A read whose ranges hold more than 65,536 delta keys
still merges them in order.

Streaming cursors run FOLD and registered aggregates over the key runs of their input,
sorting it on the group keys when it does not arrive that way, and DESCRIBE describes
each batch of solutions as it arrives, so the strict policy admits both. A LIMIT without
OFFSET reaches a SERVICE that reads no input and a full-text search with a constant query,
and a registered property function that declares `prefix_output` runs a batch of input
at a time. A request with `execution=streaming` commits its response after the cursor's
first batch instead of after 1 MiB. Both executors answer an EXISTS in BIND or an
OPTIONAL condition from the key set of its pattern, and automatic execution streams such
a BIND. On an 8-vCPU Namespace instance at 10.5M quads, automatic execution of a COUNT
grouped by BIND(EXISTS) went from 860 ms to 8.4 ms.

`sparkles serve` runs one query that reads no data on a scratch in-memory dataset before it
reports ready, and maps its executable's code into memory on a background thread, so that
the first request after a start does not build the query path or fault in its code. The
mapping adds about 100 MB of shared file pages to the resident set. `--no-warm-up` and
`--no-code-prefault` turn the steps off, and the embedded library takes neither. On forge
the first cold `path-plus` takes 1.80 ms at 10.5M and 2.49 ms at 1.05M instead of 3.52 and
4.15 ms, which meets roadmap item 4's target against Oxigraph.

On Linux, a server on a processor with performance and efficiency cores runs the threads
that serve requests on the performance cores, and its query pool leaves one logical CPU
free for every four efficiency cores. Before, the pool held every logical CPU, and a
request that waited for it often finished its sequential work on an efficiency core.
`serve --request-cpus all` keeps the earlier placement, and `RAYON_NUM_THREADS` still
sets the pool's size. The default pool on such a processor is smaller, 18 threads instead
of 20 on an Intel Core i5-13500, which a query bound by its parallel work can feel.
Request work runs on the performance cores only while at most one request per physical
performance core is in flight, and on every CPU when more are. With every request on the
performance cores, sixteen concurrent readers and a writer on an Intel Core i5-13500
answered about 0.86 of the reads and 0.66 of the writes a second of
`--request-cpus all`, since the performance cores were full while the efficiency cores
idled.

A cursor batch of BIND or FILTER rows whose expressions are expensive, such as date
functions and decimal arithmetic, is mapped over the query pool instead of on the
request thread, and the rows it holds while it does count against the query's memory
budget. A query text whose automatic cursor answers whole in 10 to 50 ms has its next
run tried eagerly, once, and settles in the faster mode. Before, DBpedia's
`births-by-decade` could stay a cursor of about 15 ms for a server's whole life where an
eager run takes 2 ms.

An OWL 2 ontology API reads the axioms of a dataset's graphs through the OWL 2 Mapping to
RDF Graphs, checks them against OWL 2 DL, EL, QL and RL, and edits them in one commit.
The new `sparkles-owl` crate holds the axiom model, both mappings with lenient and strict
reads, a functional-style writer and the profile checks. The library's `ontology`
feature adds `Dataset::ontology()`, and the server, which builds it by default, serves
`GET /$/ontology/{ds}`, `GET /$/ontology/{ds}/axioms`, `POST /$/ontology/{ds}/check` and
`POST /$/ontology/{ds}/axioms` with the caller's grants. The CLI adds
`sparkles ontology summary|axioms|check|edit` and `sparkles ontology check FILE`, which
exits with status 1 when the ontology is outside a profile it names. `mise run test:owl`
runs the W3C OWL 2 test cases.

The library builds the options of a query with `sparkles::QueryRequest`, which applies a
`sparkles::Budgets` of timeout, rows, memory, rows produced and spill bytes, a caller's
lower budgets, an inference view and a cancellation flag. The server builds every query
endpoint's options through one caller context, and the MCP tools and the bindings apply
their limits through `Budgets`. A GraphRAG build now runs under the server's `--max-rows`,
query memory, rows-produced and spill budgets and `--update-timeout`, and the
`/$/graphrag/{ds}` read routes under `--timeout` and the same budgets. Before, neither had
a server timeout or budget, so a large build or report read could outrun the limits that
every other query meets.

`spk:hybridSearch` and the MCP memory tools fuse ranked lists with one library function,
`sparkles::rank::fuse_rrf`, and read full-text hits through one `text:query` call,
`sparkles::handles::text_call`, and one reader, `TextIndex::hits`, which reads a given
snapshot. Their results and order are unchanged. A text search without highlighting, in
the library and over `GET /{ds}/text?highlight=false`, now returns a matching literal as
stored. It used to lose the private-use characters U+E000 and U+E001, which mark a
highlighted match, from the literal.

The library names the reasoning of a query with `sparkles::reasoning::ReasoningMode`
and selects its inferred data with one `InferenceView` from `Dataset::inference_view`.
The view gives the query options, the input of incremental views and the source of an
explanation. The server's `reasoning` parameter, the CLI's `--reasoning` and the MCP
tools' `reasoning` argument read a mode and apply its view, and each reads the data it
read before.

The library chooses how a query runs in one function. `sparkles::sparql::choose_execution`
takes a `Consumer`, which states the mode a caller asked for, the mode it runs in without
one and what its consumer needs, and returns the execution mode or a refusal of a cursor
inside a write transaction. `ExecutionMode::parse` reads the names `eager`, `streaming`
and `auto`. The HTTP query endpoint, `sparkles query`, the Node addon and the FFI use it,
and each chooses the mode it chose before.

Incremental circuits can annotate each row with provenance (spec F13 §5). An internal
circuit that keeps rows takes `count`, `lineage` or `why` through
`InternalSpec::with_provenance`, and `annotated_rows()` returns each row with the number
of its derivations, the atoms its derivations use, or its minimal witnesses, at most
`maxWitnesses` (8 by default). Input quads are named by a 128-bit `FactKey` over their
terms' vocabulary keys, which `resolve` maps back to quads, and a row that `MINUS`,
`NOT EXISTS` or an unmatched `OPTIONAL` keeps names the condition that has no match.
Deletions are exact. A row whose witnesses did not fit in the bound is reported as
truncated, its reported witnesses are always real, and it is exact again once the extra
derivations are removed. Circuits without a provenance setting are unchanged. On an
8-vCPU Namespace instance at 200,000 people, the median annotated pass of three runs was
at most 0.025 ms above the plain one for each benchmark view. `lineage` made a state up
to 80 times larger and `why` up to 8 times, and an annotated build of a three-pattern
join took 2.2 seconds against 9 ms.

Incremental views maintain property paths with `+` and `*` (spec F13 §4.3) instead of
evaluating them again at each commit. A fixed-point operator keeps each reachable pair
with the one derivation that first reached it, follows only the walks that reach a
changed step, and deletes by backward and forward rederivation, so a pair that another
path still reaches is never removed. The step can be any path of IRIs, inverses,
sequences and alternatives, under `GRAPH` and inside `EXISTS`, `NOT EXISTS`, `MINUS` and
`OPTIONAL`, and `*` adds its zero-length rows as the query engine does. Paths with `?`,
negated property sets or nested closures are still evaluated again. The operator's state
takes about 40 bytes for each reachable pair. The reasoner's forward rules plug into the
same operator through `sparkles_reasoner::fixpoint::RuleProgram`. On an 8-vCPU
Namespace instance at 200,000 people, a pass that changed a path took 0.02 to 0.24 ms at
the 95th percentile, against 2.3 to 82 ms for evaluating the path again, and the state
was up to 11% larger. Building a path view with a constant end took up to 3.3 times as
long.

Server code can attach internal circuits to a dataset's incremental views runtime
(spec F13 §3.6) with `Runtime::attach_internal`, or `Dataset::attach_internal` in the
library. Such a circuit keeps a query's rows, or counts the changed facts per key in each
commit through an accumulator sink, so that a fact added by one commit and removed by a
later one counts 2, a replacement within one commit counts 2 and a deletion counts 1, as
the change feed lists them. The runtime applies an accumulator's circuit one commit at a
time, also when it is behind, and keeps the counts per commit, so a read of the counts
after any commit they cover is exact and a commit whose changes are not known is
reported as unknown. Internal circuits read through an `InternalAccess` that only the
embedding process constructs. They have no `view.json`, are not listed under
`/$/views/{ds}`, are not read by `SERVICE view:read`, and no route, binding or MCP tool
reaches them. `RuntimeStats` counts them as `internal_circuits`.
`scripts/nsc-writes.sh` and `mise run bench:nsc-writes` take `--views none|async:N`, which
defines N table views on every store before the writes. `commit:Q` and `graph:N` are
refused until the server maintains views at commit and keeps graph views.

Administrators record a dataset's evidence settings with `GET` and `PUT
/$/evidence/{ds}/settings` and stop protecting one graph with `POST
/$/evidence/{ds}/detach`. Rust applications use `sparkles::evidence::configure` and
`sparkles::evidence::detach`. The settings add `decisions`, `supports`, `identity` and
`projections` roles and named review `policies` to `sourceRecords` and `proposals`.
Enabled settings make every role graph a managed graph of the evidence owner, so
ordinary writes to it are refused, and a configuration never stops protecting a graph.
`Store::enable_managed_at` and `Store::detach_managed_at` change the managed-graph
registry only at an expected revision. `Store::managed_snapshot` returns the registry
and its owners' settings from one load, and `Store::managed_settings` returns one
owner's recorded settings.

Durable source holds keep the commits that evidence references name readable.
Administrators list, acquire and release them with `GET` and `POST
/$/evidence/{ds}/holds` and `DELETE /$/evidence/{ds}/holds/{id}`, and Rust applications
use `sparkles::evidence::holds`, `acquire_hold`, `release_hold` and `reconcile_holds` or
`Store::acquire_hold` and its companions. History trimming, the retention window and
its limits, compaction and generation retirement keep every held commit, and an
in-memory dataset keeps its held states. A branch that a hold names is refused deletion
with `409 branch-held` unless `DeleteOptions::release_holds`, `?releaseHolds=true`, which
needs `admin`, or `sparkles branch delete --release-holds` releases its holds first.
`sparkles check` counts holds among retained generations. The Rust client's
`BranchDeleteOptions::release_holds` sends the new parameter.

`POST /{ds}/claims/resolve` verifies evidence references without writing. A stored fact
names its dataset and branch by identity and is read at exactly its commit, through the
caller's view of that dataset and branch, and a commit at or below a branch's starting
point is read from the upstream that serves it. A record resolves only as an
authenticated record of the dataset's protected evidence graphs, with a receipt that
names this dataset and one of its branches, and a passage's selector is checked against
its rendition's retained text. A missing, unretained and unreadable reference all answer
`422 evidence-unavailable`. The other outcomes are `422 incomplete-evidence`,
`unanchored-evidence`, `span-mismatch` and `origin-not-reproduced` and `409
immutable-record-conflict`. One resolution shares a 64 MiB allowance with the request
deadline and cancellation. Rust applications use `sparkles::evidence::resolve::Resolution`,
and `Store::snapshot_of_branch_limited` reads a branch by identity at an exact commit
within a cap without opening a cold branch store. `Store::listed_branch_name` names a
listed branch by its identity.

`POST /{ds}/claims` and `sparkles::evidence::propose` publish authenticated evidence
proposals. One batch of source revisions, renditions, passages, references, claims,
links and assessments is one commit of the evidence owner, and claims never assert
their propositions. The route needs `write` through the update endpoint, update grants
on the written graphs and read access to the referenced records and facts. Record IRIs
derive from the dataset, the caller and the record's keys. The server records each
record's receipt, creation activity and `ev:recordDigest`, each source revision's
`ev:firstAvailableAt` and the operation, an `ev:Operation` whose agent is the caller. A
repeated `idempotencyKey` returns the first receipt, and the codes `409 head-changed`,
`409 idempotency-conflict`, `409 immutable-record-conflict` and `503 authority-changed`
are new. The stored facts of the dataset that a proposal references are held before
its commit, and holds of operations that never published are released after an hour.
`GET /$/server` advertises `capabilities.claims`. `managed.json` is now format 2, which
gives each managed graph a protection nonce. Older releases refuse format 2, and this
release reads format 1 as graphs that take no typed writes until they are protected
again. A proposal records the nonce on the operation and on each record, and resolution
requires both, so a record written while its graph was detached answers
`origin-not-reproduced`. Evidence resolution reports each record's `recordDigest`.
Revoking a token, ending a session and a login that evicts sessions now wait for the
typed writes those credentials authorized that are publishing, and releasing a source
hold waits for a commit that is publishing a reference to it. The
vocabulary adds `ev:Operation`, `ev:graphProtection`, `ev:payloadDigest`,
`ev:idempotencyKey`, `ev:sourceHold`, `ev:recordDigest`, `ev:retainedBytes`,
`ev:locator` and `ev:reportedRights`.

`POST /{ds}/claims/review` and `sparkles::evidence::review` append immutable review
decisions under a named policy of the evidence settings, and a decision supersedes the
target's current decision by naming it. An acceptance of a positive claim of an admitted
kind with the required scope records an `ev:AcceptanceSupport` and projects the claim's
proposition into the policy's output graph. Each occurrence owns its own support, and a
projected triple leaves the output graph when no live support owns it.
`POST /{ds}/claims/withdraw` and `sparkles::evidence::withdraw` record an
`ev:Withdrawal` of claim occurrences, which ends their supports. A reviewer must read
an acceptance's evidence, and a hidden record answers as an unavailable target. Every
read of a review is made at its required `ifHead`. The codes `409 policy-changed`,
`409 target-changed`, `409 decision-superseded`, `409 target-withdrawn`,
`409 evidence-conflict` and `503 projection-unavailable` are new, and
`capabilities.claims` lists both routes. The vocabulary and shapes add
`ev:supersedes`, `ev:AcceptanceSupport`, `ev:Withdrawal`, `ev:Projection` and their
properties (spec C25 Phase 2).

Identity proposals are reviewed into reversible resolution maps (spec C25 §6, roadmap
item 81). A claims batch takes `identities`, which name two to 64 entity IRIs as a
possible match or as distinct entities and assert no `owl:sameAs`, and `identityGraph`.
Evidence settings take `matchingPolicies`, each with its version, boundary, decisions,
maps and output graphs, as an additive amendment of `evidence.json` format 1 that a
build without it refuses as unreadable settings. `POST /{ds}/claims/review` under a
matching policy decides proposals, and the policy's output graph holds the current map
as `ev:resolvesTo` triples from each member of a cluster to its representative. An
accepted separation keeps entities apart, and joining them is the new `409
identity-conflict`. A split is a superseding decision, and every change of the
decisions a map follows writes an immutable `ev:ResolutionMap` revision with the
decisions it added and ended. The review answer adds `mapRevision` and `changed.map`
with the entities whose selected entity changed. `POST /{ds}/claims/identities` and
`sparkles::evidence::resolve_entities` read the current map, and `capabilities.claims`
lists the route. Evidence links and assessments may target identity proposals. A
revision records the identity graphs of the boundary it was built from, and a map one of
them has left, or whose graph was protected again, answers `projection-unavailable`.
Identity reviews need read grants on every identity graph of the boundary, and one
operation retains at most 64 MiB of entity identifiers. The resolution read leaves out
a proposal or decision whose triples the caller's view hides in part, so it neither joins
a cluster nor reveals its decision. The vocabulary and shapes add
`ev:preferredEntity`, `ev:ResolutionMap`, `ev:mapRevision`, `ev:adds`, `ev:ends`,
`ev:resolvesTo`, `ev:mapsProtection` and `ev:boundaryProtection`.

Assessments name the records they consumed, and the assessments that depend on changed
evidence can be found (spec C25 Phase 3, roadmap item 81). An assessment's `inputs`
names up to 64 claims, assessments, identity proposals, source revisions, review
decisions, acceptance supports or resolution map revisions, written as `prov:used`, and
an assessment without them keeps its digests. `POST /{ds}/claims/dependents` and
`sparkles::evidence::find_dependents` answer the authenticated assessments in readable
proposal graphs whose target or inputs name a changed record, optionally transitively,
and `Changed::identities` gathers what an operation changed. `capabilities.claims` lists
the route.

Materialization closes transitive relations, `rdfs:subClassOf`, `rdfs:subPropertyOf`
and `owl:sameAs` with closure operators instead of joins, and derives the same facts.
An operator condenses a relation's strongly connected components and computes each
component's reachable set once, and `owl:sameAs` closes its classes with union-find.
On forge, `sparkles infer` materializes OWL2Bench with 2 universities under OWL 2 RL in
5.0 to 5.3 s instead of 53 s, and OWL2Bench with 5 universities in 44 s at 9.5 GiB of
RSS, where it ran out of 14 GiB before. Programs with a rule that is not monotonic, programs that read lists and
build them, incremental updates and query-time reasoning still evaluate these rules as
joins.

`sparkles serve --prewarm` records the decoded blocks and resident file pages that each
persistent dataset used, at shutdown and every `--prewarm-interval` seconds, and reads them
again in the background after the next start is ready. On forge at 10.5M, with the list of
a warm pass, cold `star-lookup` took 3.3 ms instead of 11.4 ms after a background read of
15 ms, and the time to ready stayed at 52 ms. It is off by default.

An index join over index format 3 reads a block whole at its first cold segment when its
ranges in that block span more than a quarter of the block's segments. Cold `star-join` at
10.5M on forge went from 85.7 to 76.9 ms, in line with unsegmented blocks. The lookahead
runs out of line from the join's read loop, because inlining it slowed unrelated queries.
Warm point lookups run 1.6% to 2.5% more instructions, which roadmap item 516 covers.

Weighted `path:allShortest` between one pair, and the cheapest weighted cycles through a
node in both shortest modes, run Dijkstra's algorithm from both ends. Weighted path
searches add costs in double-double arithmetic everywhere, so paths whose weights have
equal sums tie whatever order the weights come in while the weights lie within a factor
of 2^28 of each other, and `path:cost` is the sum rounded to the nearest double. A search could return one of two such paths before, as with weights
0.1, 0.2 and 0.3 added in opposite orders, and paths with weights of very different sizes
can report a slightly different cost than before. Among equally cheap paths the order of
`path:pathIndex` can differ from earlier releases.

An OPTIONAL whose right side is a triple pattern reads it only for the distinct keys of
an evaluated left side when its cost model says probing is cheaper (`probed_optional`).
A FILTER comparison of a column with numeric, `xsd:date` or `xsd:dateTime` constants
decides most rows on their ids (part of `range_pushdown`). An ORDER BY key equal to a
BIND or SELECT expression orders by its variable (`bound_order_keys`). On forge at 10M,
BSBM Explore `q7` and `q8` now take 3.8 ms instead of 5.2 and 5.8 ms, ahead of
Oxigraph, and BI `q3` takes 31.5 ms instead of 41.4 ms. A recheck of SP²Bench `q11`
at 10M on forge measured 3.46 ms against QLever's 43.56 ms, so it leaves the loss list.

Group commit fences write through. Writers leave the log to the leader of their fence,
which writes the whole prefix's records and new terms through the same `O_DIRECT` and
`O_DSYNC` handles as an ordinary commit when they fit in preallocated space, so a fence
persists without a device cache flush on a drive with FUA. A larger prefix is written
with buffered writes and `fdatasync` as before. The next fence synchronizes while the
last one publishes and applies its full-text changes. Staged full-text documents count
in the queue's 4 MiB limit, and the quota and the free-space reserve count queued records
and terms, and a fence's preallocation, until their fence writes them. Queued records
now wait on the heap, at most 4 MiB per dataset, until their fence writes them. The delta
vocabulary writes a large set of terms as several chunks of at most 1 MiB, or of one
longer term, so a fence with more than 4 GiB of new terms stays readable. On `forge` the fences issued 0.001 to 0.005 device cache flushes per commit instead of
1.00 to 1.14, and four writers on the spatial dataset at 1.05M committed 2.05 times as many
transactions/s with the drive in its slow state. Flushing fences were faster than
write-through ones in three of ten pairs. The reading that the data fit, which the
fence histograms of later runs support, is that those flushing processes ran with the
drive in its fast state and the write-through ones spent part of their time in each.

Group commit fences write their commits' messages and digests through as well. Grouped
commits queue their annotation records, and the fence's leader writes them to
`annotations.bin` at the same time as the prefix's records and terms, through an
`O_DIRECT` and `O_DSYNC` handle when they fit in preallocated space, so a fence of
annotated commits no longer flushes the device cache. Ordinary commits write their
record the same way before their log records. The file grows by zero bytes in steps of
64 to 256 KiB, which the quota does not count, and a close cuts them. The format of the
file is unchanged. On `forge`, four grouped writers whose commits all carry a message
committed 2.10 times as many transactions/s on the spatial dataset at 1.05M and 2.21 times
as many on the full-text dataset, and serial commits with a message reached their p50 in
0.62 times the time, with about 0.005 device cache flushes per commit instead of 0.5 for
the writers and 1.1 for serial commits. Probes on `forge` that alternate a write-through fence and a flushing
fence every second found the write-through fence faster with the drive in each state,
at 0.24 against 0.34 ms in its fast state and 1.61 against 1.71 ms in its slow state.

`anthropic` model providers use Anthropic's prompt cache by default. Every call marks
its system text for the cache, Ask also marks the grounding that every question of a
dataset shares and the question with its own grounding, which repairs read back, and
ingestion marks the vocabulary that every chunk shares. Ask's draft prompt now puts the
dataset's common prefixes, classes and predicates first and the question after its
grounding, and each list continues under its own heading in the question's part, so
the model reads the same lines in a different order. `promptCaching: {"enabled":
false}` turns caching off for a provider, and `promptCaching.ttl: "1h"` keeps prefixes
for an hour. Token budgets, the daily provider budget, GraphRAG build ledgers and the
evaluation proxy's cost cap price a cache write at 1.25 times uncached input, or 2
times with the 1-hour TTL, and a cache read at 0.1 times. Step records and usage objects
add `cacheWriteInputTokens`, `cacheWrite1hInputTokens`, `cacheReadInputTokens` and
`budgetTokens` when a provider used its cache, `pricing` takes cache prices, and
`sparkles_ask_tokens_total` adds the `cache_write` and `cache_read` directions. The
`tool` structured-output level of the `anthropic` kind offers its strict tool with
`tool_choice: auto`, since current Claude models refuse a forced tool choice.

Change feeds, live queries and long polls end with `access-changed` when the session
or token they were opened with expires, including a session's idle timeout. OIDC
sign-ins decide admission and the session lifetime under the policy current after the
provider exchange and create the session only if no reload completed meanwhile.

A view whose stored `view.json` asks for an option that only a later phase supports,
such as a `graph` view, maintenance at commit, other branches, `keepCommits` or
provenance, no longer runs as a `table` view on `main`. The views are checked when they
load and on every attach, and such a view is listed as failed with `unsupported-option`
until it is defined again. The other views of the dataset open and run as before.
A view definition may now name `onFailure` and `declassify`, the members that spec F13
adds for commit-time and graph views. Their defaults, `suspend` and `false`, run as
before and are not written to `view.json`, and other values are refused with
`unsupported-option`. A stored `view.json` of
format 1 with such a member used to make every view of the dataset unreadable and now
marks only that view failed.

A view or live query with a `GRAPH` inside another `GRAPH` now evaluates that group
again at each commit that touches it. The outer graph variable was unbound in every row
before, and a constant outer graph was not required to exist. View checkpoints of the
older compiler are built again from the data.

The planner moves a VALUES table into a `GRAPH` that holds a UNION, joins a table and a
UNION that are both under a named `GRAPH` in the same group, and moves a table through a
FILTER or BIND that reads its variables when the pattern under it binds them in every
solution. The memory reader's union of the default graph and the named graphs, with its
graphs in a table, now looks up the table's rows inside each branch. A table that names
the graph variable, that the pattern may leave unbound or that has an UNDEF cell the
FILTER reads stays outside, so answers do not change. On 10.1 million quads on atlas,
these shapes took 42 to 522 ms before the change and under 0.5 ms after it.

`sparkles fmt`, `POST /$/format`, the MCP `format` tool, `sparkles lsp`, the
WebAssembly module and the shapes editor's Format button now format SHACL Compact
Syntax. The formatter keeps every comment, checks that its output reads back to an
isomorphic shapes graph and that formatting it again changes nothing, and applies
`prune-prefixes` and `align-values`. `.shaclc` and `.shc` files and the media type
`text/shaclc` name the language, and the new `shaclc` value joins the `language`
fields of the HTTP and MCP formatters. Directory walks now format `.shc` files, which
they skipped before. The SHACLC lexer, reader and writer moved to the new
`sparkles-shaclc` crate, which `sparkles-shacl` re-exports as `compact`.

`ORDER BY ?v LIMIT k` over one triple pattern reads the IRIs of the base vocabulary in
value order, and in ascending order reads plain strings from the low end of the
vocabulary. A literal's vocabulary key ends its lexical form with a 0xFF byte, so a form
sorts after the longer forms it begins. The reader looks up the prefixes of the last
string it read, which are the only unread strings that can still rank ahead. SP²Bench
`q11` at 10M reads 120 rows instead of ranking 603,577 decoded strings, and took 0.13 ms
against 127 to 141 ms in a local server A/B. The planner keeps the plain sort for literal
columns whose first rows are not plain strings, such as language-tagged labels.

Jena's TriX, RDF Thrift, RDF Protobuf and RDF/JSON now work wherever the W3C syntaxes do.
`Dataset::load_str`, `load_str_into` and `dump_graph` take any syntax, and the new
`Dataset::load_bytes` loads the binary ones from memory. SPARQL `LOAD` reads all four
from files and over HTTP, and asks for them in its `Accept` header. The JVM binding loads
them from a stream or a file, and the Node.js binding accepts them in `load`, `dump`,
`parse` and `serialize`. The loader reads these syntaxes straight from the file or body
through their streaming readers, so `sparkles load`, `Dataset::load_file`, uploads, Graph
Store writes and the Python `Dataset.load` no longer write a temporary N-Quads copy. A
malformed RDF Thrift or RDF Protobuf body now reports how many statements were read
before the fault. The decompressed-size cap of the server still bounds a Thrift, Protobuf,
RDF/JSON or TriX body by the size of its quads as N-Quads, as the rewrite did, and it
also counts the bytes read. A body that expands through a prefix is refused with `413`.
Loading a file in one of these syntaxes takes 11 to 22 percent less time and no longer
needs the disk room of the copy.

`sparkles lint`, `POST /$/lint`, `sparkles lsp`, the WebAssembly module and the new MCP
`lint` tool now check N-Triples, N-Quads, JSON-LD and SHACL Compact Syntax as well as
SPARQL, Turtle and TriG. The term rules apply to every language. SHACLC also gets the
prefix rules, and JSON-LD gets `unused-context-term`, a hint whose fix removes the term,
and `unmapped-key`, a warning for a key that no context maps. In Turtle, TriG and JSON-LD
shapes, the SPARQL in `sh:select`, `sh:ask`, `sh:construct` and `sh:update` literals is
linted with the prefixes of `sh:declare` and SHACL's pre-bound variables, and each finding
is placed inside the literal. The shapes editor lints Turtle and SHACLC shapes while you
type. `sparkles lint` walks `.nt`, `.nq`, `.jsonld`, `.shaclc` and `.shc` files, and
`--list-rules` shows the languages of each rule. A `--fix` on a Turtle or SHACLC document
with an undefined prefix used to fail with `unsafe-fix` and now applies its fixes. The MCP
tool takes rule levels as camelCase `options`. JSON-LD documents are expanded with
`oxjsonld` to check that a fix keeps their dataset. `POST /$/lint` now answers `415` with
`unsupported-language` for RDF/XML instead of `400`. A document with many findings is
placed in one pass, and the lint checks its deadline on every path, so it keeps to its
timeout. JSON-LD queries come from the document's expansion, every JSON-LD fix is checked
against the expansion before it is offered, and an embedded query whose holder is
ambiguous, or whose source string cannot be proved, is skipped. The bounded isomorphism
check of the SHACLC formatter and the linter no longer canonicalizes small graphs exactly,
so a few symmetric blank nodes cannot run past the deadline. The query editor no longer shows the
findings of a lint that answered after the query changed or linting was turned off.

The Python `Dataset.load` reads a file object once, as a stream, in every syntax and
parse mode. Into an empty dataset it runs the bulk loader with its parallel encoders,
where it used to insert the quads one at a time into a transaction, and into a dataset
that holds data it uses one transaction. Automatic and streaming mode no longer copy the
file object to a temporary file, and Jena's syntaxes no longer pass through an N-Quads
pipe. Buffered mode keeps the stream in memory up to `auto_buffer_bytes` and continues
into a temporary file past it. `Dataset.replace` from a file object replaces a long
stream through the bounded bulk path, and it now stops for Ctrl-C, its cancel token and
its timeout. A load of a 5M-triple N-Triples file object takes 2.2 s instead of 21 s and
peaks at 1.2 GiB instead of 3 GiB of RSS, and a stream that ends within 8 MiB still
goes into an empty dataset by a transaction. N-Triples and N-Quads streams are parsed in
parallel blocks, at most two at a time, which hold more memory than a load of the same
file by its path. A block buffer grows as it fills, which also spares small compressed
line-based files a 256 MiB buffer. An exception that the file object's `read` raises now
propagates as itself. Ctrl-C stops the load at the next read, and the store runs the
main thread's signal handlers right before it publishes, so an interrupt during the load
no longer lets it commit. A handler's write to the dataset that is loading raises
`ConflictError` at once instead of waiting for the load's writer lock. In Rust, `SourceData::Reader` and `Source::from_reader` give
the loader a stream that it reads once, and `WriteOptions::before_publish` takes a hook
that the store runs right before it publishes a write. Code that matches every variant of
`SourceData`, or builds a `WriteOptions` without `..Default::default()`, needs the new
variant or field.

Signing in, minting a token and expiry pruning no longer move the shared authority
generation. Concurrent logins of other users succeed, cached Basic credentials stay
cached, and other users' change feeds, live queries and long polls keep running.
Logout and token revocation end only the streams of the revoked credential. An
authentication that keeps overlapping a policy reload now gets `503` with code
`authority-changed` and `Retry-After: 1` instead of `403` or `401`, and the refusal
spends none of the pre-authentication budget.

Backups and persistent clones carry the views' definitions, captured under the store's
writer lock with the data. Manifest entries name each definition's kind and file
version, and the manifest requires the `definitions` feature. Older releases refuse to
restore or verify such backups, and their garbage collection keeps the blobs. Restored
and cloned views stay suspended in a `view.json` of format 2, which older releases
refuse, until a rebuild resumes them. Restores refuse unsafe, duplicate, unknown,
oversized or damaged definition entries before publishing, and a backup whose
definitions a restore would refuse fails before it uploads anything. View definitions
are limited to 1 MiB, and a `--read-only` server refuses view rebuilds.

Node graph overviews retain one absolute deadline across their native subqueries
instead of renewing the timeout for each query.

Graph overview groups and facets in the Rust library start a relative timeout once
for the whole answer, so every binding and caller shares one deadline across the
overview's queries. GraphQL history selection honors a caller's absolute deadline.

Controlled permission preparation refuses a snapshot that another policy already
masked, unless the mask is the requested policy's own. A policy that hides no
triples keeps the existing stricter mask.

Controlled permission preparation now charges a view only for the policy and mask
storage it retains, not for the input snapshot or the delta it shares. Delta
vocabulary lookup probes the index instead of scanning entries, and a cold mask
writes its permutations in parallel. On a 100,000-quad uncompacted delta the smallest
admitting cap fell from 431 MB to 41 MB in a release diagnostic. A cached GraphRAG
disclosure index is no longer charged to each request, and a cold one skips
disclosure rows that repeat a recent graph and footprint, which took a 20,000-row
index from 24 ms to 0.18 ms.

Catalog disposal now refuses raw shared state, Store and BranchSet aliases and preserves
exact owners on refusal. Resident source leases retain real catalog openings without
changing StoreHandle variants or granting managed-write authority. Built-in close links,
member drop witnesses and final family admission protect rename, delete and backup swaps.
Recovery checks existing roots and original identities, and uncertain delete moves retain
their original bytes instead of creating an empty replacement.

A dataset close callback that calls a catalog management method during a delete, rename
or in-place restore now gets a `catalog-disposing` conflict at once instead of waiting
forever on the catalog's management lock. The new `Catalog::defer` queues such a call to run
on the same thread once the disposing call has released the catalog. Deferred calls are
kept only in memory, and a panicking one is logged without stopping the others. A
reserved clone or restore publication refused this way changes no files.

A close callback that panics during catalog delete or rename no longer drops the dataset
from `config.json` on the next save. The dataset stays registered and closed until the
catalog reopens. Catalog startup refuses only a registered dataset whose directory or
CURRENT file is missing and serves the others. Retained delete bytes are named
`.kept-<name>-<token>`.

An in-place restore no longer fails with "the source family still has live owners" when
a views worker round briefly holds the dataset as the swap closes it. The swap retries
its ownership proof until the drain time ends.

Spilled ORDER BY can retry a smaller sort piece after a transient decoding reservation
fails. Infallible expression failures still stop the query, and memory caps stay enforced.

The successful dataset rename response is described under OpenAPI's `application/json`
media type. Its `name` and `renamedFrom` fields and wire behavior are unchanged.

Persistent datasets remain locked while an embedded caller retains a branch Store
or BranchSet after main closes, including when the branch was removed or retired.
The root lock stays held through those owners' resource destruction.

Dataset and branch administration emit audit events across HTTP, local commands and
MCP. Clone events follow actual registration and preserve the initiating actor and
selected source commit. Successful scratch expiry records a system actor, while failed
authorized operations record bounded codes without request payloads or credentials.

Rust Store snapshots and trusted Dataset history handles accept per-read memory,
cancellation and deadline limits while preserving exact retained branch origins.
Cold inherited reads prepare retained metadata and WAL state without recovery writes.
Bounded WAL replay polls cancellation and deadlines while verifying transaction checksums.
Pruned branch-time reads refuse unresolved states with the original selector and no
invented commit number, including equal timestamps after clock clamping.

History queries report the overlapping part of a recorded gap when the requested
window ends before the gap's final commit. The same inclusive bounds apply to
ascending, descending and filtered requests.

Background tasks release their server handles and task slots before publishing a final
status, including cancelled tasks whose work never ran. Closing the last server handle
after task completion releases the catalog lock without racing the worker's teardown.

The version 1 valid-time resource profile supplies RDF vocabulary, SHACL shapes, an
import normalization contract and typed active-claim and overlapping-claim stored-query
definitions. It preserves uncertain endpoints and temporal verdicts without asserting
the claim's proposition. C27 Phase 1 remains incomplete until server-owned availability
and backdating refusal pass A4; ordinary RDF timestamps do not authenticate that boundary.

Rust query callback bookkeeping remains available while thread-local owners are
destroyed. Late snapshots and callbacks retain the existing family and captured-view
checks, including sticky failures for a transaction retained by an earlier owner.

Dropping the last dataset handle now waits for its incremental views worker to
release the store before returning. Worker acquisition and shutdown are synchronized,
so a temporary host reference cannot leave the dataset directory locked after close.
A handle released by a host callback finishes shutdown after its enclosing view
operation releases its metadata locks. Synchronous callbacks, nested operations and
host replacement follow the same lifetime protocol. View operation tracking remains
available during thread-local object destruction.

Indexed nearest-neighbour ordering can join candidate batches with independent query
components. It continues searching when joins or filters discard an entire batch and
preserves duplicate solutions. Connected filters run before unrelated cross products.
Index-probe filters keep their original binding scope, with generic fallback for volatile
filters or filters that could observe new bindings after a move.

ARQ UUID aliases, unresolved dynamic function calls and effectful ARQ calls are excluded
from result-cache reuse and repeated independent nearest-neighbour inputs. These paths
share expression-purity checks while result caching retains its stricter treatment of
query-clock values.

The full-text integrity check retries segment replacements made by merges even when the
commit stamp stays the same. If the index keeps changing throughout its three attempts,
it requests another check instead of reporting missing files from superseded metadata.

The product of a decimal and a nonzero integer and the quotient of two integers are now
computed in one 128-bit operation, with the same results and overflow errors as before.
Decimal results take their inline ids without being written as text and parsed again,
and YEAR, MONTH, DAY, HOURS and MINUTES read the fields of an inline date or dateTime.
DBpedia's `births-by-decade` at the 50M slice takes 4.7 ms warm and 29.8 ms cold on
atlas instead of 48.9 and 64.5 ms, and on the full 1.24-billion-triple store it takes
58.9 ms warm on forge instead of 161.7 ms.

Eager results are now serialized into an 8 KiB buffer of the engine's own and written to
the response in pieces of that size, where the serializers used to write a few bytes at a
time through the response writer's checks. On forge the 300,191 rows of `optional-chain`
at 10.5M reach the client in 150.8 ms instead of 220.4 ms, `order-by-full` and `star-join`
take 19% and 30% less client time, and a plain SPARQL JSON answer of a small query takes
up to a third fewer instructions. The serializers are now compiled
with the engine, so their speed no longer moves with unrelated changes to the server. The
rows reported for an answer that stops partway are still the rows the client received.

The query route no longer names the query's patterns in the plan of an answer that does
not show the plan, which is every format but the Sparkles format, and an in-process
SERVICE call no longer names them in its dropped plan. The explain routes, MCP and the
library keep them. A plain SPARQL JSON request of a small query runs up to 5.8 thousand
fewer instructions.

`scripts/nsc-bench.sh` now records the compilers of each binary and refuses to compare
two binaries built with different ones unless `--allow-mixed-compilers` is given.

`mise run bench:nsc` and `bench:nsc-writes` take `--build-host local|auto|HOST` and can
build their revisions on a build host over ssh, in a memory-capped scope that holds the
host's heavy lock, so the release link no longer has to fit on the machine that runs the
screen. Without `SPARKLES_NSC_BUILD_HOSTS` they build locally as before. `build.txt`,
`build.json` and the run manifests name the host that built each binary.

`scripts/nsc-bench.sh` reruns the queries it flags, at an execution-time ratio of 1.10 or
more, on the same instance in 8 rounds of 40 timed requests, and reports both passes.
`mise run test:partitioned` runs the nextest tests in shares on several machines from one
archive and checks that the shares ran every selected test. `scripts/ci.sh --changed
BASE` narrows a lane's Clippy and tests to the packages its change can affect.
`scripts/premerge.sh` checks the generated clients, binding lock files and Python parity
list of a merged batch. `scripts/gate/gate.sh` refuses to start on a host that lacks the
free disk after `mbx gc`. nextest retries the tests that `.config/nextest.toml` lists as
flaky and reports each retry. The four longest tests run as one test per configuration.

The batch gate selects its checks from the batch's diff. `scripts/gate/select-checks.py`
maps the files that changed since the merge base with `origin/main` to the
`scripts/ci.sh` tasks, the conformance suites and the spill matrices that they call for,
and the gate runs those without `--force`, so mise's task cache skips a check whose inputs
already passed on the gate host. Build configuration, the CI scripts and files that no
rule covers run everything, and `scripts/gate/nightly.sh` runs every check with `--force`
on `origin/main` each night. The conformance half goes to a second gate host only when
one is free. `gate.sh --cargo-jobs`, `GATE_CARGO_JOBS_HOSTS` and a default from each
host's memory cap set the compile jobs. `mise run test:w3c` and the spill matrices run
their tests in parallel, which took the W3C suite from 433 to 82 seconds on a 20-core gate
host. The binding checks key their task cache on the crates the bindings compile, and
seven more slow tests run as parallel parts with the same cases.

The first run of a query text that the server does not remember now runs on the thread
that received it under the request's timeout when the server has been idle for 10 ms,
instead of on the blocking pool. On forge that took about 1.8 ms off a fresh server's
first request, and the BSBM explore mix, whose texts are all new, kept its speed. Such a run cannot be cancelled by a client disconnect, only by its timeout, and a
text whose run is slow or fails, or that contains `SERVICE`, runs on the pool. A SERVICE
IRI now names this server only when it is written in the URL parser's own spelling, so
forms such as `127.1` or a path with `..` are ordinary HTTP calls.

Automatic execution now streams groupings and counts over an estimated 20,000 input rows
or more whose EXISTS and NOT EXISTS are FILTER conjuncts that a key set answers. On a
Namespace instance at 10.5M quads these ran 0.68 to 0.99 times as long as eagerly. An
EXISTS in BIND, an OPTIONAL condition or a larger expression keeps the plan eager.

A finished eager SELECT or ASK now keeps only its result's estimate in the query memory
pool instead of its query's peak, so a held result or a Python or Node result object no
longer reserves the memory of the tables it was built from. CONSTRUCT and
DESCRIBE results keep their peak as before.

MCP tool calls and resource reads now wait for the query memory pool like other queries
and answer `503` with `Retry-After` when the admission wait passes, where they used to fail
with `server-memory`. The queries of `sparkles ask`, the GraphQL draft, reasoner
diagnostics, the Graph Store DELETE and tabular uploads now charge the grant their request
was admitted with instead of taking a second one or none.

With the query memory pool on, the server now admits a query or update after its body has
arrived, so a client that sends slowly no longer holds 16 MiB of the pool while it sends.
Uploads, patches and Graph Store writes no longer take an initial grant or wait for the
pool, and a release of memory wakes only the waiters that fit.

A SERVICE call from the SPARQL query or update endpoint to this server now runs in
process under the caller's principal, grant and deadline, where it used to wait for the
memory pool behind its caller and fail with `503`. Only an IRI that names the configured
public URL or the bound listener exactly counts as this server, and such calls nest at
most eight deep.

Automatic execution now streams a plan without spill when its eager output is expected
to outgrow the memory the query may use while the cursor's own state fits. BSBM BI's q4
with ProductType6, a `FILTER NOT EXISTS` over a Cartesian product, now answers at 10M in
15.1 s with 282 MB of server memory under the default pool, where the pool refused it. A
request that needs more than the whole query memory pool now answers `507` without
`Retry-After`, since a retry cannot succeed.

In the JVM library, `abort()` or a timeout that raced the end of a query could throw
`IllegalStateException` because the query's native object had just been released. Such a
cancel is now ignored, since the query has already finished.

The reasoner's limit of 50 million inferred triples is now a setting. `sparkles infer
--max-inferred N`, `serve --reason-max-inferred N`, the `maxInferred` field, form field
or query parameter of `POST /$/reason/{ds}`, `ReasonRequest::max_inferred`, Python's
`max_inferred=`, Node's `maxInferred` and the JVM's `ReasonOptions.maxInferred` set it,
and 0 removes it. A request may only lower the server's limit, and a higher one is
refused with `400`. A run past its limit now fails with the error code `inferred-limit`
instead of an invalid-input error, so Python raises `SparklesError` with that code where
it raised `InvalidInputError`, and the message names the rule that produced the most
candidates and the settings that raise the limit.

The `small` memory profile no longer slows cold lookups. A prefetch request may add an
eighth of the block cache, but at least 64 MiB or a quarter of the cache, whichever is
smaller, so the profile's 256 MiB cache admits the parallel decode that a cold
`star-lookup` at 10.5M needs. Caches of 512 MiB and more keep the eighth.

Group commit now covers datasets with a full-text, spatial or embedding index, which used
to take the ordinary path. On a Namespace instance whose synchronizations were slowed to
4 ms each, four writers on such a dataset committed about twice as fast and sixteen
writers about eight times as fast. On the instance's own synchronization of about 0.1 ms,
four writers gained nothing and sixteen writers about 1.6 times. On `forge` and `atlas`,
whose drives synchronize in 0.25 to 1.7 ms, four writers committed 1.5 to 2.4 times as fast,
single commits stayed within 5% of the ordinary path's latency, and readers of a full-text
or spatial index kept theirs under a paced load, which meets every gate of spec X09
section 17.9. A fence costs more than an ordinary commit when the drive is slow, because it
ends with two device cache flushes where an ordinary commit writes through. A commit falls
back only while a full-text index recovers or rebuilds or while a spatial index builds or after its build
failed, and `sparkles_group_commit_fallbacks_total` reports these as `text-recovering`,
`text-rebuilding` and `geo-unavailable` in place of the old `text`, `geo` and `embed`
reasons. A full-text search on a transaction that started from a commit still in flight
waits for that commit's fence. `--no-group-commit` and `SPARKLES_GROUP_COMMIT=off` still
turn grouping off.

On a store of more than ten million quads, the schema reports of the MCP tools,
`check_query` and `sparkles ask` take the counts of predicates and classes from the
statistics of the index build, corrected exactly for the changes since and for graphs
outside the selection, and say `"basis": "statistics"`. A selection that leaves out
graphs with more than a million quads is still scanned.
The kinds of a predicate's objects are measured when a tool needs them, from a sample of
8,192 stored literals above 200,000 quads. On DBpedia's billion quads a `check_query`
took 52.7 seconds and 11.1 GiB and now takes 0.3 seconds and under 500 MiB, and an
Ask takes about two seconds instead of 100. `--schema-statistics-above QUADS|off` on
`serve`, `mcp` and `ask` sets the threshold. `/{ds}/schema` and `sparkles schema` still
scan. A dataset keeps up to four schema reports, one per selection, instead of one.
`describe_schema` leaves `maxPerSubject` out of a report from the statistics and adds
`objectsSampled` to a predicate whose objects were sampled.

The planner moves a VALUES table that shares variables with a UNION of the same join
into each branch, so each branch looks its rows up by index instead of reading every
quad of its pattern. It moves at most 10,000 rows, keeps the table outside a BIND or
FILTER that calls a non-deterministic function, and leaves a UNION with a SERVICE, a
LATERAL or a property function call as written. `link_entities` and the terms list of `check_query` failed on the
2 GiB query budget on DBpedia for this reason. `sparkles ask` gained
`--query-memory-mb`, 2048 by default as in `sparkles mcp`.

The server's query memory pool is on by default. It holds half of the memory the process
may use, less the configured caches, and at least 256 MiB. Each query and update request
reserves 16 MiB when it is admitted, so a host whose pool sits at the 256 MiB floor serves
at most 16 concurrent queries and updates. Further requests wait for
`--query-admission-wait` and then answer `503` with `Retry-After`.
`--total-query-memory-mb 0` turns the pool off.

`--cache-mb`, `--result-cache-mb`, `--service-cache-mb` and `--history-cache-mb` now size
one cache for the whole server instead of one per dataset. The default result cache fell
from 512 MiB to 256 MiB and the default history cache from 1 GiB to 512 MiB.
`StoreOptions::default` takes the same result and history sizes, which changes the
defaults for library users. `--memory-profile small` sets smaller sizes for constrained
hosts.

A plain query takes memory from the query pool in steps of 64 KiB, so it can hold up to
64 KiB of the pool beyond its estimate. That removed most of the pool's cost on queries of
a few microseconds. The server and the Python, JVM and Node.js libraries call mimalloc
through its plain entry points, so a full decoded block column takes 256 KiB of heap
instead of 320 KiB. A server with ten datasets at `--cache-mb 256` used 493 MiB of
anonymous memory after the suite instead of 573 MiB.

Queries over HTTP, in the local CLI, in Node and in the JVM library now run in automatic
mode by default. A plain scan that is expected to return at least a thousand rows from
immutable blocks streams as a cursor, and so does a grouping that reads an estimated
20,000 rows or more, counts over OPTIONAL and MINUS included, since the cursor's column
kernels measured 0.50 to 0.91 times the eager time on such queries. Every other query
runs eagerly as before. A streamed
answer that fails after its first 1 MiB aborts the transfer after a `200` status, so
only a completed transfer is a complete answer. A streamed answer reports no total in
advance. The native metadata of a scan of a thousand rows or more therefore reports an
unknown total with `send`, and a Node result of such a scan has no `size`, where both
used to appear for every answer under a million rows. For Rust callers
`ExecutionMode::default()` is now `Auto`, and `Dataset::query_execution` uses it, while
`Dataset::query` stays eager. A request opts out with `execution=eager`, a server with
`serve --default-execution eager`, the CLI with `--execution eager`, Node with
`execution: 'eager'` and Jena with `Sparkles.STREAMING_EXECUTION` set to false. A server
remembers a streamed answer that completed in one body in under 10 ms as a quick query,
as it does an eager one, and runs its next request eagerly in place.

A Jena result that streams can throw from `hasNext()` partway through, and Jena queries in
a write transaction run eagerly. A Jena query iterator now throws
`JenaTransactionException` when it is read after its transaction has ended, eager or
streamed, where an eager result used to hand out its remaining rows. This covers an
iterator created in a read transaction and first read after the transaction ended, and
a final `hasNext()` after the last row when it comes after the end of the transaction.

The deadline of a streamed answer now counts the query's own time. The time a query spends
blocked on its reader, which is the response channel over HTTP and the gap between two
pulls in Node, no longer counts against `timeout`, so a slow but steady reader of a large
export is not cut off. Over HTTP a client that reads nothing for longer than the
request's timeout ends the stream as a timeout. This applies to `execution=streaming` as
well. A local `sparkles query --timeout` still counts the time its output is blocked.

`sparkles serve` spills to disk by default, and `--spill off` turns spill off. A streamed sort without LIMIT, a grouping, a
DISTINCT, a hash join and a long run of equal keys in a merge join write what does not
fit in their memory budget to `--spill-dir` (default `<data>/.spill`) and finish. The disk is limited by `--spill-max-mb` for the
server and `--query-spill-mb` for one query, a request may lower the latter with
`spill-mb`, and a query over it fails with the new `spill` budget and `507`. With spill
on, automatic execution also streams a query that eager execution would hold in more
than half its budget, and runs an eager SELECT that exceeds its memory budget once more
as a cursor unless it calls SERVICE anywhere. In `SELECT DISTINCT … ORDER BY` the
DISTINCT runs below the sort, numbering its input rows so that the sort keeps the order,
and may spill. A spilled hash join keeps its probe input's order only when an operator
above it may rely on that order, and otherwise emits its partitions in turn.
`--spill encrypted` seals every spill frame with AES-256-GCM under a random key for each
file held only in memory, so a changed, moved, reordered or truncated frame fails the
query. When the spill directory cannot be used, sits on tmpfs or ramfs, is not owned by
the server's user or is writable by others, the server fails to start with `--spill on`
or `--spill encrypted` given, and without `--spill` it logs a warning and runs without
spill. `--spill off` leaves the spill directory unopened. `--spill-max-mb 0` is refused. `/$/server/memory` adds a `spill` object and
`/$/metrics` the `sparkles_spill_*` series, `sparkles_spill_eager_retries_total`
among them. A streamed grouping over a join can concatenate a `GROUP_CONCAT` in another
order than an eager one, which SPARQL allows, and an ordered subquery fixes the order in
both. Rust callers set
`QueryOptions::spill` and `max_spill_bytes`, and `BudgetKind::Spill` is a new variant.

A cursor operator that reaches its end gives back what it and the operators below it
hold for reading, such as the decoded block that each scan keeps charged, and a later
pass of a spilled grouping or DISTINCT sizes itself from the memory it has when it starts.
A spilled hash join below a grouping of COUNT, SUM, AVG, MIN and MAX, or below a FILTER
under such a grouping, no longer writes its output a second time to restore its probe
input's order, so a spilled SUM or AVG of doubles may round differently in its last bits
than in memory. A SUM or AVG of integers keeps a 128-bit running sum and is unbound only
when the final sum leaves the `xsd:integer` range, where it used to fail whenever a
partial sum did. A
DISTINCT over input ordered on some of its columns holds one run of the first order
column at a time instead of every row it emitted.

At 10.5M on forge with eight threads, the grouping above a spilled join takes 1.5 s
under a 4 MiB budget where it took 16.4 s, and writes 101 MB where it wrote 444 MB. A
DISTINCT over input ordered on its first column holds 1.2 MB where it held 479 MB, and
the cursor takes 174 ms where it took 800 ms. A server with spill on and the same server with spill
off returned the same answers to all 30 synthetic queries, and their server times had
geometric means of 0.991 and 0.995 for spill on over spill off.

A streamed FILTER over an index scan reads the scan in morsels of whole index blocks and
filters each morsel in parallel when every conjunct is a key test on the scan's key
column, and a STRSTARTS filter reads only the blocks its prefix can match. At 10.5M with
eight threads on an 8-vCPU AMD Namespace instance,
CONTAINS, STRSTARTS and LANGMATCHES filters over names and titles now take 0.91 to 0.95
times their eager time, where they took 1.48 to 7.99 times. More threads hold more morsel
scratch at once, 13.5 MB in the ledger at eight threads against 11.8 MB before.

A streamed range top-k no longer reads the parts of its range whose ids do not follow
value order into memory. It ranks them in parallel morsels of one index block and keeps
only its best rows, so its memory no longer grows with the range. A default graph made of
several graphs still holds each triple once across the morsels. At 10.5M with eight
threads on 8-vCPU AMD Namespace instances it takes 0.89 to 1.06 times its eager time over
several runs, where it took 1.33 times.

A streamed answer's term cache sorts its vocabulary ids with a stable sort that merges
the columns already in index order. With the parallel filter, a STRSTARTS filter over
names in native JSON at one thread takes 1.01 to 1.03 times its eager time, where it
took 1.30 times.

`sparkles migrate --check` exits 1 for a database with an interrupted run, which a server
refuses until `sparkles migrate` runs without `--check`, and its JSON report adds `opens`.
`sparkles migrate` keeps the mode and owner of every file it copies, and it must run as
the database's owner or as root.

Group commit is on by default for persistent stores. Concurrent commits of a dataset share
one synchronization of the log, and each commit is still acknowledged only once it is
durable. On `forge` four writers commit about 1.8 times as fast as before and sixteen
writers about 5.4 times as fast, while a single writer's latency is unchanged. A dataset
with a full-text, spatial or embedding index keeps committing on its own. The global flag
`--no-group-commit` or `SPARKLES_GROUP_COMMIT=off`, `false`, `no` or `0` turns grouping
off, and an unrecognised value of the variable logs a warning and keeps it on. Node's
`Dataset.open` and `Catalog.open` take `groupCommit`, and Python's `Dataset`,
`Dataset.open` and `Catalog` take `group_commit`, both `true` by default. The JVM library
follows the default and has no option. Embedded Rust sets `StoreOptions::group_commit`,
which now defaults to `true`. Grouping costs memory. Each persistent dataset may hold up
to 64 queued commits or 4 MiB of log records, plus the snapshots of commits in flight,
whose size was not measured. The hidden `--experimental-group-commit` flag is removed, and
passing it is a usage error.

The closure a dataset keeps for incremental reasoning runs holds only the derived triples
and reads the input graphs from the store's indexes. On LUBM-style data with 13.1 million
triples it took 918 MiB instead of 2,267 MiB for RDFS and 1,226 MiB instead of 2,654 MiB
for OWL 2 RL, and a run that reads the closure back from a persistent dataset took 40% to
73% of its previous time. This trades speed for memory. A change of 1,000 triples with a
kept closure took 1.3 to 4.9 times longer at 16 threads, up to 142 ms on that data,
because it reads the input graphs from compressed blocks. The kept closure now remembers
the answers of its lookups of the input graphs between runs, up to 64 MiB charged to the
memory budget, and the searches of a deletion round run in parallel. That brings such a
change to 12 to 31 ms for RDFS and 51 to 88 ms for OWL 2 RL at 16 threads on that data, 1.0
to 1.6 and 1.5 to 2.4 times its time before the closure dropped the explicit facts, for 10
to 18 MiB more kept memory. The goal of roadmap item 87 is 1.2 times, so the item stays
open. A read that the remembered answers serve counts in `baseScans` as the scan it
saves. `serve --reason-cache-triples` now counts derived triples only, so the
same limit keeps the closure of a larger input, and `baseScans` of an incremental run
counts every read of the input graphs.

`literal-not-in-datatype` finds ill-typed literals by a scan of the vocabulary that it
remembers per generation, instead of a query over every literal value, which took 11 to 12 s
on 13.1 million triples and now takes under 20 ms. The generation keeps the ids of at most
262,145 ill-typed literals, 2 MiB, and frees them with itself. With the inferences included,
it also reports the literal typings among the generalized triples of an RDFS or OWL 2 RL
materialization, read from the closure the dataset keeps or from the generalized triples a
persistent dataset saved, with the basis `uses-inferences`. They are reported for the
literals that the checked graphs hold. For Rust callers,
`sparkles_reasoner::diagnostics::diagnose_with` takes these typings, and
`sparkles_reasoner::literal_typings` reads them.

The Ask evaluation harness converts Text2SPARQL'25 (`scripts/text2sparql-convert`, the
DBpedia set and the CK25 corporate set) and LC-QuAD 2.0 (`scripts/lcquad2-convert`).
Every converter that recomputes gold answers on a database now also compares them with
the answers the source publishes and records the load manifest of that database. The
paid wrapper `scripts/eval-ask-anthropic` lists the ledger's charges that stand at an
upper bound with `--held` and replaces one with the billed amount and its evidence with
`--reconcile`. That is how the $1.002560 that the 2026-10-15 pilot left unresolved can
be settled once the billed amount is known. An amount above the held charge needs
`--allow-raise`, and the evidence is 10 to 1000 printable characters. The wrapper
decodes a reply that comes back gzip or deflate encoded, settles any fault of a request
at its bound, and charges Sonnet 5.5 cache reads at the published $0.20 per million
tokens. The DBpedia gold rewrites leave literals and comments alone, never reuse a
variable of the query and also rewrite `COUNT(*)`. A sampled LC-QuAD 2.0 set records how
many questions it sampled.

Ask grounding now reads from the data which predicates the linked entities use as
subject and as object, and which a sample of 200 instances of the two classes that best
match the question use, and lists them by namespace with their counts. The queries run
as the caller, each within five seconds and the MCP limits, and search the readable
named graphs only when the caller can read one. `link_entities` takes `popularity`,
which orders label matches by how many triples name each one, counted up to 2000, and
reports that count as `uses`. Ask asks for it, so a well-connected entity comes before
a namesake that shares its label. Mention detection keeps a capitalized "The" inside a
question and a number after a name. The draft prompt says that the context lists only
part of the vocabulary and asks for one predicate per relation instead of a UNION or a
`VALUES` list of candidates. A first-draft prompt grows by about 8%, and each Ask runs
two to three more bounded queries per linked entity and one per matched class.

The Ask evaluation scores every case under the guarded secondary policy
`rdf-term-set-projected-guarded-lenient-v3` beside the strict score. It applies the gold
errata `gold-errata-v1`, drops empty-string rows, compares numbers by value, matches an
unambiguous label to the gold IRI it names, fails an answer with more than three extra
columns and sets apart passes that rely on a predicate column or on rows the projection
drops. An Ask child that SIGKILL or a failed allocation ends is the failed case `killed`
instead of a harness fault. `scripts/qald9plus-convert --split train` converts the
QALD-9-plus training split, and `eval_support/grounding_recall.py` measures from saved
prompts whether each gold term reached the prompt. The dry-run fake provider reads
prompts that arrive as cached text blocks.

`sparkles ask --questions FILE` asks every question of a JSON-lines file with one store
and one model configuration and prints each result in input order, and `--jobs N` runs
up to N questions at once. Each question keeps its own deadline and budgets, and a
failed line gets its own error result. `scripts/eval-ask-anthropic` asks each phase
through one such child in a 16G systemd scope, holds each case's projected cost before
its line is sent and keeps the outputs in question order. Caches stay warm across a
phase's questions, which changes latency but not answers.

Ask has four repair options. The exploration, on by default, drafts once more after a
draft gives no query or an empty result, with further link candidates and the predicates
the entities use. The shape check repairs once when a result does not fit the
question's form, `drafts` asks up to five first drafts and keeps the checked, complete
result most of them share, and type hints link mentions with the classes the words
around them name. These three are off by default. `assistant.json` sets the options
under `repairs`, `POST /{ds}/ask` takes `explore`, `shapeCheck`, `drafts` and
`typeHints`, and `sparkles ask` takes `--explore`, `--shape-check`, `--drafts N` and
`--type-hints` with `--no-` forms. A request or a command line overrides the dataset. An
exploration's sample values and a shape repair's rows reach the model only when the
dataset's `send` policy lets the draft and repair providers receive rows.

An `openai` provider takes `promptCaching` with `enabled` only, false by default. When it
is true, an Ask repair goes as the first draft's user message, unchanged, followed by a
second user message with the repair and the format. OpenAI writes a cached prefix only
where the latest user message ends, so the repair then reads the prefix that the first
draft wrote, where before every OpenAI repair missed the cache and paid the write price
again. The settings form still offers prompt caching for the `anthropic` kind only.

The `openai` provider preset starts with GPT-6 Luna in place of `gpt-5-mini`. In a
comparison of six Claude and OpenAI models on 150 held-out QALD-9-plus questions, Luna
answers 106 at $0.0021 a question, within the noise of the best model's 113, and is the
cheapest per correct answer. The `anthropic` preset keeps Sonnet 5.5 by the same rule.
Both hosted presets give their model the settings the comparison used, a 200,000-token
context and effort `medium` with its output limit, in the CLI and in the Add provider
form.

`scripts/eval-ask-paid`, which `scripts/eval-ask-anthropic` still runs, takes a run
file's `provider`, so a paid run can ask OpenAI's GPT-6 Luna, GPT-6.1 Terra and GPT-6.1
Sol through the Chat Completions API under a wallet of its own, capped at USD 50 per
ledger. The proxy prices OpenAI's cache reads and writes, checks the model that served
each reply for both providers, and its ledger, now format version 3, names its provider.
Model configurations take `reasoningEffort`, which an `openai` model sends as
`reasoning_effort` with `max_completion_tokens` and an `anthropic` model as
`output_config.effort`, and an OpenAI answer's cached and written prompt tokens count
as cache reads and writes. Sonnet 5.5 cache reads cost $0.10 per million in the proxy,
as the Console export billed them.

The Ask evaluation scores under `rdf-term-set-projected-columns-v2`. An answer with more
columns than the gold, such as a name beside each IRI, is projected onto the gold's
columns and its rows compared as a set, where the first policy scored any extra column
as wrong. Each row also reports the accuracy without projection and how many correct
answers needed one, and `--scoring-policy rdf-term-set-global-columns-v1` scores under
the first policy. `scripts/eval-ask-rescore` scores a run's saved answers again under the
current policy without calling a model, and the paid wrapper records every request and
reply, key redacted, in `replies.jsonl`.

RML-Core join conditions can be written as expression maps. The `rml:childMap` and
`rml:parentMap` of a join condition take a reference, a constant, a template or a
function, and the join compares the strings they make. A join with an expression map runs
in memory, and one with plain references still runs in SQL when both tables are in one
SQLite database. The `rml:UnsafeIRI` term type now inserts template values without
percent-encoding and fails the run when the result is not a valid IRI. All RML-Core test
cases except RMLTC0027b pass, whose expected output holds IRIs with spaces.

The W3C CSVW test suite is vendored under `testsuite/csvw` and run by
`mise run test:csvw`. All 270 RDF tests pass in minimal and standard mode. To get there
the converter checks UAX 35 number patterns, date, time and `dateTime` bounds, binary
lengths in octets and the consistency of datatype and metadata properties, and it
converts common properties that are JSON-LD node objects or value objects to RDF, where
it failed before. It adds `rowTitles`, schema references given as URLs, foreign keys that
reference their own table and `_col.N` names for columns the metadata does not describe.
Library users can set `tabular::Options.lenient` with `csvw::parse_with` to follow
CSVW's processing rules, which warn about a problem and use the default and keep a cell
that fails its datatype as a plain string. The default stays strict, and the command
line and uploads do not expose the mode.

A bulk commit and a compaction switch to a new generation through one shared function,
and the compaction's last catch-up sync uses the store writer's vocabulary-sync worker
instead of starting a thread for each sync. A bulk commit reads the size of its new
log before it switches `CURRENT`, so a failed read no longer leaves the writer on the
old log after the switch (X14, item 474).

The `pruned_join_order` optimization switch is gone, because the planner now orders
joins with the program on cost summaries only. `SPARKLES_DISABLE_OPTIMIZATIONS` warns
about the name as it does about any unknown one. A group of up to 12 inputs that share
more than 128 variables now keeps the greedy plan instead of the exhaustive program's
(X14, item 475).

The optimization switches `flat_hash_join`, `selective_columns`, `delta_statistics`,
`filter_key_ranges` and `filter_id_ranges` are gone, and their optimizations always
apply. `SPARKLES_DISABLE_OPTIMIZATIONS` warns about these names, and
`Optimizations::NONE` now uses the flat hash table, selective column decoding, the
corrected statistics and the key ranges of a fixed string start (X14, item 476).

Every reader of RDF syntax names, file extensions and media types uses one registry,
so the aliases that one place accepted work everywhere. `--format`, `format=` and
syntax names accept `n-triples`, `n-quads`, `rdf/xml`, `rdf-xml` and `xml` wherever
they name a syntax, `.owl` and `.xml` files read as RDF/XML in ShEx schemas and Fuseki
configuration files, and `.json` configuration files read as JSON-LD. Durations accept
`ms` and compound terms such as `1d 12h` everywhere the server or the backup policy reads
one, and the auth configuration accepts weeks. The change-log index syncs its directory
after it replaces its file. `sparkles map draft` escapes line breaks and quotes in table
and column names, including in the template of a table without a primary key, which
could produce invalid Turtle, and escapes backslashes in template column names (X14,
item 477).

The environment variables `SPARKLES_NUMERIC_COLUMN` and `SPARKLES_WRITEBACK` and the
hidden server flags `--no-wal-direct-writes` and `--no-group-commit-idle-direct` are
gone. They selected an implementation for comparisons, and the numeric column, steady
writeback, direct log writes and the idle group bypass now always apply outside tests
(X14, item 478).

### Fixed

A classifier that keeps its state between runs no longer misses a subsumption that only
Tier D finds after a change. The run chose its tier over an interner that still held the
expressions of removed axioms, of added axioms outside OWL 2 EL and of an earlier run's
normalization outside OWL 2 EL. A removed self restriction, a removed use of the top
object property or a self restriction in an axiom outside OWL 2 EL thus kept Tier D from
the disjunctions in the ontology. With `A ⊑ ∃r.Self`, `B ⊑ C ⊔ D`, `C ⊑ E` and `D ⊑ E`,
removing the first axiom lost `B ⊑ E`. A run with axioms outside OWL 2 EL now starts again
with a new interner once the interner holds such an expression that the choice of tier
reads and a fresh run would not. Changes to plain class axioms keep the state.

Query-time reasoning with `reasoning=demand` no longer derives about the whole OWL RL type
closure for every query (roadmap item 911). The schema completeness proof gave up on
LUBM's schema and left every schema relation open, so LUBM query 1 took about 3.2 s at
10 universities. The proof's abstraction now scales, its result is kept
for each schema table, the schema pass reads the profile's axioms, a session estimates a
demand's cone only for EXPLAIN and `auto`, and specialization compares rules by their
structure. Query 1 now takes 1.9 ms with OWL RL and 1.2 ms with RDFS, against 1.8 ms and
1.3 ms before the proof. Other OWL RL queries remain up to 1.35 times slower than before
the proof, which item 911 follows. A query that runs and reads no
materialization leaves `estimatedDerived` out of its `Derive` nodes, and an EXPLAIN that
does not run the query still gives it.

Seven tests that failed batch gates on a loaded host, and passed on a quiet one, now give
the same result on any host (roadmap items 451 and 667). Each failed on a wall-clock limit
or a race and not on a wrong answer. Where a limit bounds the work, the tests count the work
instead, as the JSON-LD probe test now counts the bytes it expands and the schema-heavy
demand differential skips a query only past the reasoner's limit of derived facts. Where the
time was the harness's own, the galloping index join test compares answers as interned term
numbers, and its slowest part takes 13 s in place of 48 s on a quiet development laptop. The cohort test of the family gate
enters under a deadline, and the cursor OPTIONAL plan test bypasses the result cache.

A long term in the same vocabulary block as a query's short terms no longer decides
whether the query runs within its memory budget (roadmap item 948). A lookup in a front-coded vocabulary without
FSST rebuilt every earlier key of the term's 16-key block in full, so a 600,000-byte
literal next to a short IRI was allocated and charged when only the IRI was wanted, and
`SELECT ?s WHERE { ?s <urn:p> ?o } ORDER BY DESC(?s)` under a 1 MiB budget was refused
before its first row although it never matched the literal. An eager decode allocated
the same neighbour outside the budget. Each earlier key is now decoded only up to the
bytes that the key after it takes, as FSST lookups already did, and a checked lookup
starts its buffer at 64 bytes, or 192 with FSST, instead of growing it from nothing. On
the instruction screen, 50,000 checked random lookups take 0.97 of their earlier
instructions with front coding and 0.69 with FSST. A long key that shares a long prefix
with the key after it is still decoded up to that prefix, and a checked lookup by key
still rebuilds the keys before it in its block, which roadmap item 949 follows.

Reading the `main` branch's information no longer holds the dataset's branch table while
it waits for the main writer. The periodic history collector takes the writer and then
the branch table, so a branch listing that ran during a collection could deadlock both,
and the server stopped answering dataset and branch requests until it restarted.

Roadmap item 798 bounds incremental maintenance after a deletion by the cost of a full
run. The deletion counts the rule instances its backward searches and its consequence
steps match and compares the run's memory with what it held when the deletion started.
Past four instances for each fact of the closure, at least 2^20, or past the closure's own
heap, at least 64 MiB, the run materializes in full and gives the same closure. Deleting
1% of OWL2Bench(1)'s data triples, whose `hasSameHomeTownWith` closure is a clique, grew
to 14.1 GiB before. It now falls back and finishes at 808 to 866 MiB of RSS, equal to
Nemo's closure. The consequences of deleted facts keep each head once, and a builtin
that binds many values, such as `listMember`, stops when its evaluation is stopped by the
bound, a memory refusal or cancellation. Items 815 and 816 follow up the witness
preparation of a deletion and the peak that a run that falls back reports.

Classification recounts retained index and context estimates consistently for fresh and
reused state. A requested partial classification preserves its tier when final retained
or taxonomy admission refuses memory, reports the original memory error and leaves
state ready for a clean retry. Server builds without ontology or MCP features compile
through their supported optional-feature routes.

Horn classification no longer charges repeated successor messages as newly stored
conclusions in its memory estimate, avoiding false memory-budget stops from those
duplicates. The attempted-application statistic remains unchanged.

HTTP history and diff filters preserve numeric objects inside direct and nested
RDF 1.2 triple terms. Integer, decimal and double objects no longer include the
closing triple syntax in their lexical value, which caused matching recorded changes
to be missed. The dependency refresh ports the vendored spargebra patches to 0.4.8,
requires oxrdf 0.3.5 and oxsdatatypes 0.2.4 across all binding graphs, and makes zero
times the smallest fractional decimal return zero consistently.

Rendering preference changes preserve unsubmitted Browse edits, retain individual and
expanded graph labels, and update open scheme pickers without losing their selection.
Equal-language labels follow the browser API's lexical ordering. Graph results retain
label statements when their values are not displayed in node captions.

A partial answer of the disjunctive rules no longer reports a class complete when the
run stopped before it made that class's context. The class's answer then held only
`owl:Thing` while its told superclasses were missing, and the ontology's consistency
could be reported as known before the context of `owl:Thing` existed. Such a class is
now left open, and an unmade context of `owl:Thing` leaves the consistency unknown.

The Linux server build links again against glibc 2.28, the baseline of the x86_64
release archive. The background prewarm thread called glibc's `gettid` wrapper, which
glibc added in 2.30, so the archive's link failed with an undefined `gettid`. It now
makes the system call directly, as the compaction and embedding threads do, and Clippy
refuses `libc::gettid` in the workspace.

The Python type stubs match the module again. `Axiom.from_json` takes its argument by
position only, as the stub and `Axiom.parse` say, and `owl.ObjectPropertyChain` has
empty `__slots__`, so it adds no layout to `tuple` and mypy's stubtest no longer reports
it as a disjoint base. A call that passed `from_json(value=...)` by keyword now raises
`TypeError`.

A quick query text no longer settles in its slower execution mode because of one cold
run. The server's history ran a text's first run as an automatic cursor and its second
eagerly, and kept whichever of those two single runs was faster for the server's whole
life. The first cursor run is cold, so on atlas three fresh servers in four answered the
synthetic `expr-bind-group` eagerly in 0.65 ms of execution instead of as a cursor in
0.41 ms once the correlation-aware estimates of item 454 made that first run about
0.2 ms slower. A text whose two modes are both quick now settles only once the slower
mode has run twice, which costs it at most two runs in that mode.

A classification with the Horn rules no longer misses subsumptions that a property chain
over an inverse gives through its mirror image (roadmap item 693). The rules of item 603
composed each told chain `r_1 ∘ … ∘ r_n ⊑ s` but not `r_n⁻ ∘ … ∘ r_1⁻ ⊑ s⁻`, which the
chain entails. With `r0 ∘ r2⁻ ⊑ r0` and `r2` the inverse of `r0`, for example, `r2` is
transitive only through that mirror image, and `A ⊑ ∃r2.B`, `B ≡ ∃r2.C` did not give
`A ⊑ B`. The inputs affected were ontologies the Horn rules take with a chain that names
an inverse, a three-operand chain over inverses, or a chain whose mirror image's result
sits under the inverse of a superproperty. A differential test found the case. It
compares random small Horn ontologies with chains, inverses, transitivity and property
hierarchies between two builds and shrinks each difference to a few axioms. Runs by the
OWL 2 EL rules alone are unchanged.

`check_query` no longer fails with `budget-memory` when a draft uses a predicate that no
instance of its typed variable's class has. On the DBpedia 2022.12.01 database the
class lookup's estimate passed the 2 GiB query memory budget, which failed the whole
check, so Ask lost the draft instead of repairing it. The lookup now writes its terms
into the query and leaves the pattern unjudged when a lookup still passes the budget.
Its suggestions profile a sample of the class through the index and rank the sample's
predicates by their share of it and their rarity in the dataset, with the namespace of
the draft's predicate first, so that a link every page has ranks below a predicate of
the class.

`scripts/premerge.sh` and the development tasks no longer fail when Boxington has
collected a checkout's managed target and left `target` as a dangling link. Premerge now
places a fresh target with `mbx sparkles-task` before its checks, with a one-line
message. The crash harness's test binary, the feature-test logs, the fetched test
suites, the GeoSPARQL benchmark checkout, the Graphalytics results and the JVM Nix
dependency script now live under `.artifacts`, where collection does not reach them.
`mise run ui:wasm` runs inside a target lease, so the module that wasm-bindgen reads
cannot be collected after the build. The benchmark and probe scripts copy a binary that
lies in the managed target to their work directory before they start it.

A rename or delete of a persistent dataset no longer fails with `409` and "still has
live handles" because the dataset's own views worker started a round at the wrong
moment. Each open dataset runs a views worker, and a round of that worker holds the
dataset until it ends. The first round of a new dataset could start after the server's
wait for holders had seen the dataset free and before the catalog checked it, which
happened on loaded hosts right after a dataset was created. The catalog now keeps the
views workers of the dataset and its open branches from starting a round while it checks
for other handles and closes the dataset, and waits up to two seconds for a round in
progress to end. Handles of clients and requests still refuse the change, and a round
that outlasts the wait answers `409` with "is still updating its views".

Zero-or-more, one-or-more and zero-or-one property paths stay within the query memory
budget and the timeout in eager execution. A path with two unbound ends, such as
`?cat skos:broader* ?c`, listed its start nodes by copying every quad of the active
graph into memory, with no budget charge and no deadline check. A sequence or
alternative path built its edge relation the same way, and the visited set and frontier
of each closure were charged only in a cursor. On DBpedia 2022.12.01, the `ASK` that
`why_empty` runs for such a pattern alone grew one `sparkles ask` process past 28 GB
under a 2 GiB budget and a 6 s timeout. Start nodes are now read a few thousand at a
time from the indexes, skipping past the quads of a node already taken. The visited set,
the frontier and the edge relation count against the budget in both executors, which
check the deadline while they scan and between index lookups. An `ASK` or a `LIMIT`
over such a path walks one start node at a time and stops once it has its rows, so the
DBpedia `ASK` answers in under a second. A closure over an alternative of predicates and
inverse predicates, such as `(dbo:wikiPageRedirects|dbo:wikiPageDisambiguates)*`, walks
from a bound or constant end by index lookups instead of first reading every edge of
the alternative. `why_empty` reports a check that exceeds the memory or row budget as
unknown, as it does a check past its time, instead of failing the whole diagnosis.

A PDF converted in a child process no longer fails with "the converter stopped on it"
on a host with many cores. The PDF parser's first parallel loop started rayon's global
pool with a thread per core, and each new thread made glibc reserve a malloc arena of
64 MiB of address space, because Rust's standard library allocates with glibc's malloc
when it installs a thread's stack-overflow handler. On a host with 20 cores the child
reserved 1.6 GiB, so it ran out of a 1 GiB limit and panicked, and a server with the
default limit of 2 GiB would fail the same way on about 32 cores. The child now caps
glibc at two arenas and its rayon pool at four threads, which it starts under its limits
before it reads the file, so the startup probe also finds a limit that the threads do not
fit. The same PDF now reserves about 400 MiB in a debug build. A refusal for a child that
ended without a result quotes the end of the child's error output, such as a panic's
message.

A delete or rename of a dataset waits up to two seconds for the requests and workers
that still hold it, such as the first round of a new dataset's view worker, before it
answers `409` with "still has live requests". Right after a create or clone, such a call
no longer fails now and then.

A view or live query whose `FILTER EXISTS` or `FILTER NOT EXISTS` holds a path that
matches the empty path, such as `:p*` or `:p?`, from a variable of the outer rows now
gives the query's answer (roadmap item 439). The circuit joined the outer rows with
the path evaluated alone, which binds the variable only to nodes of the active graph,
while `EXISTS` substitutes the outer value and the zero-length step matches it whether
or not the graph holds it. `FILTER NOT EXISTS { GRAPH ?g { ?x :knows* ?y } }` kept a row
for an `?x` that no named graph held. Such an `EXISTS` is now evaluated again by the
engine at each pass that touches its footprint. The compiler version changes, so view
checkpoints of an older release are refused and their views are built again.

A FILTER of a group no longer runs before the group's other patterns can bind its
variables. The planner placed a FILTER on part of the join as soon as that part could
bind every variable of it, even when a UNION branch, an OPTIONAL, a failed BIND or an
`UNDEF` of `VALUES` left one of them unbound and a later pattern of the group bound it.
The FILTER then saw the variable unbound and dropped rows that SPARQL keeps. Such a
FILTER now runs once every pattern that binds its variables has joined. An equality
among them still keys the join of two parts of the group that share no variable, so
the fix adds no Cartesian product, and every other FILTER is placed as before.

`{ ?x :p 1 } UNION { ?y :q 1 } ?z :r ?x FILTER(sameTerm(?x, ?y))` returns the row in
which the second branch's `?y` meets the `?x` of `?z :r ?x` (roadmap item 433). The same
holds for `=`, `!=`, `STR`, `BOUND` and conjunctions of them, and for an OPTIONAL group
in place of the UNION.

`VALUES ?x { UNDEF } ?x :knows+ ?y FILTER(BOUND(?x))` returns the rows of the path,
which binds `?x` (roadmap item 434). The same holds for the `*`, `?`, sequence and
alternative paths and for `VALUES` tables that mix `UNDEF` and bound rows.

A transitive path whose object is bound by the patterns before it, and whose subject an
`OPTIONAL` or an `UNDEF` leaves unbound in some solution, returns the paths of that
solution. `{ {} OPTIONAL { ?a :none ?x } } { ?b :r ?y . ?x (^:q)+ ?y }` returned no row,
because the walk started from the values of `?x` and passed over the unbound one. It now
starts at the end that every solution binds.

A zero-length path joins a term to itself in the empty default graph of a query that has
only `FROM NAMED` clauses, so `SELECT * FROM NAMED :g { :a :q* ?x }` returns `:a`. It
returned no row before.

A variable of a sub-select inside `EXISTS` that the sub-select does not project is no
longer replaced by the outer variable of the same name when the rest of the `EXISTS` group
reads the outer one. `?x :p ?y FILTER EXISTS { { SELECT ?z { ?z :p ?x } } BIND(?x AS ?w) }`
now keeps each `?x` for which the sub-select has any solution. An initial binding of the
request still replaces its variable everywhere, also inside the sub-select.

`=`, `!=`, `IN` and `NOT IN` no longer find the `NaN` of `xsd:double` or `xsd:float` equal
to itself, as XPath's `op:numeric-equal` defines it. `sameTerm`, joins, `DISTINCT` and
`GROUP BY` compare terms and keep one `NaN` equal to the same `NaN`.

A dataset can set how long its scratch branches may sit idle before they expire, with
`memory.scratchBranches.ttl`. The value is a duration from `1m` to `3650d`, such as
`24h`, or `off`. It overrides `--mcp-scratch-branch-ttl` for that dataset, so the flag
is now the default for datasets without the setting. The server reads the settings at
each pass, which starts whenever `--mcp` runs with `--mcp-allow-update`, and
`list_branches` and `create_branch` report `expires` from the dataset's value.
`sparkles mcp --loc --allow-update` now expires idle scratch branches too, from the
datasets' setting alone, once when it opens the databases and every ten minutes after
that. `--no-scratch-expiry` turns it off for a session. A stdio session without the
setting behaves as before.

On `serve`, idle scratch-branch expiry now needs `--mcp-allow-update`. Before, `--mcp
--mcp-scratch-branch-ttl DURATION` deleted idle scratch branches without it. Operators
who run that combination no longer get expiry, and must also pass `--mcp-allow-update` to
keep it. The same applies to a dataset's `memory.scratchBranches.ttl`. A server without
`--mcp-allow-update` never deletes a scratch branch, and one with `--read-only` never did.

### Behavior

The `owl-rl` profile now has every rule of the OWL 2 RL/RDF tables except `eq-ref`,
`dt-type2`, `dt-eq` and `dt-diff`, so OWL 2 RL materialization derives more facts. It
adds `prp-key` for keys of 1 and 2 properties, `cls-maxqc4`, the `owl:equivalentClass`
and `owl:Nothing` conclusions of `scm-cls`, `scm-op`, `scm-dp`, and the axioms of
`prp-ap` and `dt-type1`. Property chains still stop at 3 properties.

`sparkles ask` decides whether a draft calls SERVICE from the parsed query, including
the patterns inside EXISTS and subqueries, instead of scanning its text. A query whose
class, variable or prefix is named like the keyword, such as `pv:Service` or `?service`,
now runs, and a query that hides the keyword from a text scan is still left unrun.

A SERVICE inside an EXISTS that the query evaluates per row is called once for each
distinct binding of the variables it shares with the outer rows, and once in all when it
shares none. A streamed query whose memory budget was nearly spent used to call it once
per row.

Open deletes a generation directory newer than the one `CURRENT` names when it is an
unfinished build of the dataset, and the deletion is permanent. A power loss during a
compaction or a bulk load can leave such a directory with an empty build marker, which
earlier releases kept until the next rebuild reused its number. Any other directory above
`CURRENT`, such as one that a `CURRENT` restored from an older copy no longer names, is
renamed to `gen-N.set-aside-<ms>` and kept, and `sparkles check` reports it. A bulk build
that a crash stopped before its switch is always set aside, as a full copy of the indexes.
Set-aside directories count toward the byte quota and appear in `sparkles migrate`'s list
of generations until an operator deletes them or renames one back. Open also
deletes the store's own temporary files, such as a `CURRENT.tmp` left by an interrupted
switch, and leaves every other `.tmp` file alone. A directory that holds generations but
no `CURRENT` is now refused instead of opened as a new, empty database.

A commit whose own log synchronization fails keeps its message, change digest and merge
record. Such a commit can still come back after a restart, and it used to come back
without them, which left a hole in the digest chain of a dataset with `--commit-digests`.
The writer stops taking commits after the failure as before, and open drops the records
of a commit that did not survive.

FastRP follows the meaning of `iterationWeights` in Neo4j GDS. The list has one weight
for each propagation, and the new `nodeSelfInfluence` parameter weights the random
starting vectors. The default `(0.0, 1.0, 1.0)` now propagates three times where it
propagated twice, so FastRP embeddings written by earlier builds differ from new ones and
a default call costs about a third more. A call whose weights are all zero with a zero
`nodeSelfInfluence` is refused. A write-back graph algorithm run now has the update
timeout instead of the query timeout.

A query plan deeper than 256 levels, as `/{ds}/explain`, the Sparkles result format and
the cursor write it, is in plan format 2. Its root has `"planFormat": 2` and its nodes
have no `id`, which a client derives from the shape. Shallower plans are unchanged.
Planning a basic graph pattern near the plan limit is faster by 1.1 to 33 times
depending on its shape, 3 to 4 times for a plain chain or its reverse. A star on one
frequent predicate gains the least. Planning observes the request's timeout and cancellation
throughout.

### Format

`branches.json` moves to format 3 while it lists a kept scratch branch, and returns to
format 1 or 2 once none is kept. `memory.json` moves to format 3 while its
`scratchBranches` holds `maxPerPrincipal` or `notifyBefore`, and stays format 2 with
`ttl` alone. Older releases refuse both by their versions, so none of them expires a
kept branch or serves a dataset with empty memory settings.

The GraphRAG state `graphrag/state.json` moves to format version 3, which records the
review policy of the last build and the claim and decision pairs each report read under
it. This release reads version 2 states as states without a policy and writes version 3.
An older release refuses a version 3 state as a newer format.

The planner statistics in `gen-*/stats.json` gain the member `correlations`, which
carries its own version, 1, and is registered as the derived kind `planner-statistics`.
It holds the remainder of the subject characteristic sets and the node characteristic
sets with their remainder. A member of another version is refused with a recorded reason,
`sparkles check` reports it, and the planner estimates as it did before. Releases without
it ignore the member, and stores loaded before it keep their estimates until the next
bulk load or full compaction.

The resource catalog is the server file `resources.json`, format 1, registered as a
server settings file. A file of another format, or one that does not parse or breaks the
catalog's rules, is never rewritten, and every catalog route answers
`503 catalog-unreadable` while the datasets keep serving.

Internal circuits are checkpointed to `circuits/{id}/main/state-{commit}.bin`, the new
derived kind `internal-circuit-state` version 1 with the magic `SPKCIRC\0`. A file of
another version is left in place and the circuit is built from the data, and an
accumulator built so counts from its build. Releases without internal circuits ignore
the directory.

`serve --prewarm` writes `prewarm.json` version 1 into each persistent dataset's database
directory. The file names the generation it was recorded for, the decoded index columns of
the block cache and the resident page ranges of the generation's other files. A start reads
only a list of version 1 for the current generation. It ignores a stale list, and it
refuses a list of another version or one that names a file outside the generation with a
warning while the dataset serves as usual. The file is derived state, and deleting it only
loses the prewarm.

`internal-circuit-state` version 2 holds an internal circuit's provenance annotations
after its state. A circuit with a provenance setting writes version 2 and one without
writes version 1, and each reads only its own. A checkpoint of a version this release
does not read is left in place while the circuit is built from the data.

`view-state` version 2 holds the state of a view whose circuit has a fixed-point
operator, after the other operators' states. A view with a property path that the
operator maintains writes version 2, and other views keep writing version 1, so their
checkpoints stay readable by older releases. Each view reads only its own version, and a
checkpoint of a version this release does not read is left in place while the view is
built from the data. `internal-circuit-state` versions 3 and 4 do the same for internal
circuits without and with provenance annotations. The incremental compiler version
changed, so views with property paths are built again once after the upgrade.

The dataset reader capability 6 marks protected managed graphs. Enabling a profile
owner raises `minimumReader` to 6 durably, writes the owner's settings file such as
`evidence.json`, and then writes `managed.json` format 1 as the commit point. That file
holds a `revision` and, for each owner, its `profile`, `settingsDigest`, `graphs`,
`visibility` and `merge` members. Releases that read only up to reader 5 refuse such a
dataset. This build keeps the dataset readable and refuses every write when
`managed.json` has an unknown format, owner or profile, a reserved `visibility` of
`hidden` or `merge` of `exclude`, or an owner settings file whose SHA-256 digest does
not match. An owner settings file of a `format` or `profile` this build does not read
refuses writes the same way. A newer `managed.json` therefore does not refuse the open,
and a backup or clone of a registry with an unknown format or owner is refused. Branches share
the registry without copying the file, and backups, restores and clones carry both
files.

`holds.json` format 1 at a dataset root records the durable source holds of the dataset
and its branches, each with its `id`, `owner`, `created` time and `commits` of
`branchId`, `seq` and, when it differs, the serving `storeId`. The first hold raises
`minimumReader` to 7, so releases that read only up to reader 6 refuse the dataset. A
file of a newer format refuses the open. A file that cannot be read or belongs to
another dataset keeps every past state and refuses hold changes. Backups and clones do
not carry it.

`evidence.json` format 1 and profile 1 now hold all six roles and `policies`, written
canonically with sorted sets and keys. A file that names only `sourceRecords` and
`proposals` still reads, with the other roles empty. An unknown member is refused.

`memory.json` is format 2 while it holds `scratchBranches`, and it stays format 1 without
that member, so datasets that do not use the setting remain readable by older releases.
A release that reads only format 1 refuses a dataset with the setting by naming both
versions, instead of ignoring the member and keeping scratch branches that the operator
meant to expire.

Index generations are written in index format 3. Each column of a permutation block is a
run of independent LZ4 frames of 2,048 rows, and a new file `<perm>.seg` beside each
permutation holds every frame's first key and compressed lengths, under the magic
`SPKSEG01` and the frame size. A point lookup, a short range scan or an index join then
decodes the frames that can hold its rows instead of whole 32,768-row columns. This build
opens format 2 generations as before, and the next compaction rewrites them in format 3
in a new generation directory that replaces the old one in one step. Releases that read
only format 2 refuse a format 3 store with an error that names both versions. At 10.5M
triples a generation grows by 3.0%, from 300.6 MB to 309.7 MB.

A bulk load or a full compaction run with the new global flag `--vocab-codec fsst`
writes index format 4. Its `meta.json` lists the feature `fsst-vocab`, and the new file
`vocab.fsst`, the primary kind `vocab-fsst` version 1 with the magic `SPKFSST\0`, holds
the symbol tables that code the vocabulary's key suffixes. `vocab.dat` shrinks by 29% on
the DBpedia 50M slice and 32% at 10.5M, and warm queries that decode many terms run up to
13% slower, so a new database stays front-coded and in format 3. This build refuses a
generation that lists an unknown feature and names it, and releases that read only
formats 2 and 3 refuse format 4 as newer. A compaction keeps the codec of the generation
it replaces unless the flag asks for another, and then it rebuilds in full. Backup
manifests carry the generation's features as `indexFeatures`, and a restore refuses an
unknown one. `sparkles stats` names the vocabulary codec, and `sparkles check` verifies the
tables.

The Ask evaluation cost ledger is in version 2. Reserve and settle lines carry a time,
and a reconcile line replaces a charge held at its bound. A reconcile line that raises
a charge carries `"raise": true`. A reader refuses a ledger of version 1, which no paid
run wrote, and of any later version. Replay also refuses a negative or non-integer
amount, a request ID that is not a positive integer, a settle without its reserve, a
carryover line anywhere but right after the header, and a reconcile that takes the
ledger past USD 25.

Spill files are registered as the derived format `spill` version 2. A file has the magic
`SPKSPL01`, the version as a u16, the operator kind, the codec, the encryption, the
column count and the file's number, then frames of up to 4,096 rows with a CRC-32 over
each frame's header and columns. An encrypted frame holds its columns sealed with
AES-256-GCM, with the file and frame numbers as the nonce and the frame's kind, place and
header as associated data, and the CRC covers the sealed bytes. Only the process that
wrote a file reads it, and a reader refuses another version, kind, codec or encryption.
Version 1 files are refused, which costs nothing, since spill files never outlive their
process. A spill directory holds a `SPARKLES-SPILL`
marker that names the format and its version.

The ShEx write guard's persisted typing, `validation-typing.bin`, is registered as the
derived format `validation-typing` version 1. The version is the u32 after the `SPXTYP01`
magic. A file of another version is discarded and the typing is rebuilt by a full
validation on the next write. The file's header also covers a digest of the schema copy.

Checked migration state in `.migrate-checked` uses JSON format 1. It records the cleanup
mode and exact old sibling directory so recovery by a later release preserves unrelated
kept copies. Unknown formats, malformed markers and bare legacy mode markers refuse
automatic recovery without changing the migration copies. Bare legacy state requires
inspection of the original directories and manual recovery or restore.

Runtime model secrets are sealed by default in builds with the default `backup` feature.
The first start seals existing plaintext values and generates `secrets.key` if no key
source was configured. Older releases require offline `sparkles secrets unseal --data
DIR` before downgrade. A data directory owned by another user needs `--secrets-key
SOURCE` or `--secrets-key none` until ownership is corrected. The format registry now
records the existing sealed v1 envelope and raw generated key without changing their
bytes or requiring a dataset migration. Unknown envelope versions are refused.

## Earlier roadmap completion records

The [prior roadmap ledger](https://github.com/kclejeune/sparkles/blob/de6141d347de586a7d62535957a071fab129fc7d/docs/ROADMAP.md#L1342-L1781)
preserves the full completion inventory and its links to spec Outcomes and
benchmark records. The entries below retain records that did not point to a
spec Outcome or workload report in that ledger. References to retired systems
and past measurements describe the state at delivery.

- **1085.** Test servers bind kernel-assigned ports by default. Subprocess harnesses read the child’s bind record before connecting. Startup tests verify that overlapping launches serve their own datasets and that an occupied explicit port fails to bind. [DEVELOPMENT](docs/DEVELOPMENT.md#known-flaky-tests)

- **654.** Memory estimate of a class and predicate lookup. The estimated plan for an ASK joining two graph unions now applies initial bindings before sizing its scans and join. On a fixture with unrelated quads, the bound and inlined forms have the same largest estimated table and similar charged execution peaks. [Query guide](docs/querying/README.md#planning-and-execution)

- **1094.** The gate's JUnit check accepts a reused Rust test pass when its receipt names the source run and the original manifest and report verify. Missing or changed source evidence fails the receipt check. [DEVELOPMENT](docs/DEVELOPMENT.md#batch-gate)

- **1265.** A rooted run with keys that item 805's rewriting declines no longer panics. When the only individuals were in axioms outside OWL 2 EL, the disjunctive rules took the run, the normalization made it rooted, and the keys marked the contexts real in rules that do not take those marks. Such a run is now not rooted and answers as a run without the option. Rooted runs that completed before give the same answers, except that some now take axioms they used to leave out. Regression tests cover each reason the rewriting declines a key, its bound, data, the bottom property, a construct without a reduction and a name with the prefix of the made-up names, and one more covers a run that now takes a minimum cardinality it used to leave out.

- **1275.** The reasoner's random closure sessions run as three tests of two seeds each, so that none of them approaches nextest's 600 s limit on GitHub's four-CPU runners, where `random_sessions_derive_what_the_joins_derive` timed out as one test. Its seeds, checks and `SPARKLES_CLOSURE_CASES` setting are unchanged. Item 930 holds the other tests near the time limit.

- **1248.** The script tests under `scripts/bench-tests` run Git without the host's settings. Every test module imports `git_isolation.py` first. The import removes every `GIT_*` variable, turns off the global and system configuration and gives new repositories an empty template directory and a fixed identity, so a `GIT_DIR` set by a hook or shell cannot make a fixture commit into another repository and no host hook, fsmonitor or signing setting runs. `test_git_isolation.py` runs three fixture tests, each alone, under a hostile `GIT_DIR`, global configuration and `GIT_CONFIG_*` settings and checks that the decoy repository is unchanged and no hook ran, and it checks that every test module imports the isolation first.

- **1233.** The OWL 2 EL classification cell of FEATURES.md is three short sentences. The detail it held, such as the taxonomies that equal ELK's and Konclude's, the time of `ore_ont_8737`, the rooted run's nominal fixtures, the surfaces of a partial answer and item 661's DL queries over MCP and the CLI, is in the OWL 2 section of the reasoning guide, which also loses a broken sentence about the bound of rooted runs.

- **1230.** The Node test of a lowered query limit no longer waits a fixed 200 ms for its two slow queries to take their permits. It probes with `noWait` queries at the original limit of two until one is refused with a `ConflictError`, which shows that both slow queries hold a permit, and fails with a message after 10 s. The engine's behaviour is unchanged. Under the old wait, a second slow query that took its permit after the first was cancelled let the next `noWait` query in, and batch 43's gate failed on that rejection that never came. The tests of the query limit, of the graph overview's wait for a permit and of existing cursors after reconfiguration share that probe in place of the same fixed wait, and their slow queries have a timeout longer than its deadline and are cancelled once the assertions are done. The file passed 20 runs in a row beside 40 busy loops on a 20-thread host.

- **1132.** The unwaited process that the benchmark-script tests left on the GitHub runner came from `test_request_insn`, whose counter test killed its child without waiting for it when the host had no performance counters and the test skipped. The test now waits for the child, the interrupt test of `test_nsc_build_host`, which left its run behind when a wait failed under load, now reaps it, and `test_zz_process_leaks`, which sorts last in `scripts/bench-tests`, records where each `subprocess.Popen` was created and fails the suite with that stack for any process left unwaited, so a new leak is named where it starts rather than as a warning in a later test.

- **1130.** `scripts/remote-ci.sh` and the gate apply a free-disk floor on ssh hosts as on Boat workers. Under the heavy lock a lane CI job needs 85 GiB free and a gate part 110 GiB, and an ssh host that is short runs `mbx gc` with `gc.min_free_size` raised to the floor before the job refuses with exit 4. On an ssh host a lane CI job also watches the free space while it runs and stops with exit 5 under 4 GiB, so the server's tests do not fail against their 1 GiB reserve, and its `TMPDIR` lives beside its worktree. The gate driver's own check only reads and warns. Both refusals write `disk-below-floor` to the job's outcome file, the driver and `remote-ci.sh` report it, and `gate.sh --hosts` shows each host against the floors.

- **1131.** A local `mise run ui:e2e` builds the formatter's WebAssembly module before the UI. The Pattern pane, the plan's pattern and Apply to query in the facets of a query need it, and the setup stops with a message when the directory that `SPARKLES_UI_DIR` names, or else `ui/build` for the default debug binary, lacks it, unless `SPARKLES_E2E_NO_WASM=1` is set. The lens tests find unlabelled nodes under their full IRIs, as the rendering preferences draw them. The outbound-policy import test asks for a link-local address, which the open server's policy refuses before it connects, although it allows private addresses.

- **775.** Each workflow that saves Boxington stores or rust-cache entries on `main` ends with a job that keeps the newest entry of each job kind and platform and deletes the superseded ones, so one push's set of about 7 GB stays under GitHub's 10 GB repository cache. The server candidate build no longer saves a store, and item 1078 looks for a smaller one. [DEVELOPMENT](docs/DEVELOPMENT.md#caches)

- **805.** The rooted run takes keys over object properties and the universal object property. A key becomes class axioms that mark the values of each named individual with a universal restriction and make two named instances that share a named value for every property equal, and the universal property becomes a symmetric transitive property that links every element to a fresh hub individual. The made-up names never reach an answer. On 392 generated ontologies with keys or the universal property, every subsumption of a rooted run is HermiT's, and every rooted run that finished agreed with HermiT but one, whose gap item 823 records. The hand cases `key-disjunction`, `top-forall` and `top-forall-conditional` agree with HermiT. ore_ont_14924, ore_ont_15803 and part of the generated ontologies pass the run's bound and give their default answer, which item 1061 follows.

- **822.** A rooted run names the individual of an existential restriction into a singleton, or into a class below one through told subsumers and conjunctions, in place of an anonymous successor term, which is F24's fifth recorded departure from the journal's rules. shoi-005, 027 and 032 of the nominal fixtures now finish within the bound with HermiT's taxonomy, 48 of the 50 in all, and 339 of 393 generated ontologies with keys or the universal property finish within the bound. Items 1061 and 1075 cover the two fixtures that still pass it.

- **1070.** A rooted run gives the subsumptions of `owl:Thing` that follow from a nominal covering the domain, since the context of `owl:Thing` is a query context and rewrites its named-class atoms over a constant back over x.

- **547.** `RuleProgram` on the fixed-point operator was measured against the reasoner's maintenance on LUBM with one and ten universities and the RDFS rules both run. Its changes and undos of 100 and 1,000 triples took 4 to 1,600 times as long, and it kept about 1,000 bytes per derived fact against the derived tier's 57 to 82, so item 837 moves the reasoner onto the operator as an exact program over its own tier.

- **827.** A query has one plan whatever its execution mode. `spk:hasPredicate` reads the predicate patterns through a resumable cursor a block of subjects at a time, and the planner, not the cursor, deduplicates a DISTINCT below its ORDER BY when the query may spill and orients an ASK or a `LIMIT 1` over a keyed join or a filtered product. Every ASK and every LIMIT without ORDER BY pulls its input through cursor operators that stop at the rows it needs, in eager and automatic execution as in streaming, unless exact index counts show its input small enough that the planner runs it whole, and a UNION under such a limit reads its branch with the lowest estimated cost to the first rows first. The eager limited executor, the first-work estimator and the filtered ASK admission are gone, and the accounting mode is read in four places.

- **701.** WatDiv `S4-2` and `S4-4` are slower under the node sets because their two candidate plans tie on estimated cost, not because the planner cannot tell spread keys from close ones. A perf profile puts the 704-key probe of `familyName` at 3 to 5 times what the galloping terms price, but the reader already reads a block whole when the keys ahead touch over a quarter of its segments, and pricing the probe honestly raises both plans alike and favours the all-merge plan, which runs 4 to 7 times slower than either. WatDiv's other probes, such as `C2-1`'s 825 keys over 123,572 rows, touch the blocks random spread predicts and still beat merges by 4 to 6 times, so no cost term was added. Item 874 follows the cause, the join estimate against a constant-object restriction.

- **702.** On atlas, keeping each group's holdings table and star factors across the candidate plans measured no faster. Planning of WatDiv `F4-2`, `F4-3` and `F4-5` took 13 microseconds less, of `S1-2` 30 microseconds more and of the short queries 0.4 to 1.8 microseconds more, with no plan changed, so the change is reverted and the [experiment](docs/PERFORMANCE-EXPERIMENTS.md#query-execution) is recorded. Item 876 keeps the per-split cost.

- **874.** A join against a pattern that a constant restricts is divided by the predicate's distinct subjects or objects at least, on the leaf and through the joins above it, behind the `domain_estimates` switch, on by default. WatDiv `S4-2` and `S4-4` take a third plan and run 0.37 and 0.34 times as long on atlas, the 32 changed WatDiv plans 0.825 by geometric mean and 2.30 ms against 2.65 ms in sum, with no query above 0.3 ms slower, and the median join q-error falls from 2.00 to 1.67 on WatDiv and holds on the synthetic store and DBpedia. The nine slower queries, 6 to 24 microseconds each, go to item 877, and the restriction's identity to item 875. The Namespace screen shows no query 10% or more slower after the rerun.

- **479.** The first release's storage formats start at `dataset.json` format 2 and generation index format 5, which lists its features and requires `vocab.idx`. Every pre-release form, the unsegmented index, the optional vocabulary index, the headerless write-ahead log, delta vocabulary version 1, dataset readers below 5 and backup key slot format 1, is refused with a message that names `sparkles dump` from the release that wrote it and `sparkles load`, no `migrate` step is registered, and the readers of those forms and the legacy framing of the log are gone. A fixture written at the cutoff commit joins the two pre-release fixtures, whose refusal the format tests check.

- **451, 667.** The tests that failed batch gates on a loaded host now hold on one. The family gate's cohort test enters under a deadline rather than with `no_wait`, since the waiter may hold the gate's mutex for a moment, and it holds that mutex itself to make the moment happen on every run. The schema-heavy demand differential skips a query only past the reasoner's limit of derived facts, not a deadline, and runs in three parts. The JSON-LD probe test counts the bytes it expands instead of timing them. The MCP plan-limit test, the all-classes justification test and the galloping index join test no longer depend on the host's speed, the last because it compares answers as interned term numbers. The cursor OPTIONAL plan test bypasses the result cache that a slow host had filled.

- **692.** The Horn rules run on ontologies with individuals, functional data properties and top properties, in one saturation with the EL rules of individuals. A context with at most one instance is singular, R7 identifies two real predecessors that an at-most restriction of a singular context counts, R8 derives `owl:Nothing` from roles that clash through a singular context, a universal restriction on the top property held by a real context is a fact, and the worlds extend to the conjunction contexts with a table of their own. At-least restrictions above one initially stayed out beside individuals until item 867 enabled them. F24, "The Horn rules with individuals".

- **728.** With counting, an exact or minimum cardinality in a negative position is the calculus's own at-most clause with the neighbours in its body and the definition's class and at-least conjunction in its head, in place of a clause of every context with a holder, an exact cardinality of one is `∃r.F ⊑ y ⊔ ≥2 r.F`, so that no context speculates about its predecessor's type, and a product derives each distinct conclusion once, with its record charged to the memory budget. A lazy clause over a non-simple role fails the simple-role check as an at-most clause does, and rooted runs keep their former translation. Ranking the at-least conjunction first diverges on `sriq-010` and was removed in item 1430, and the hypothetical successor keyed by its predecessor measured no faster and was not kept. The three files of the item still fall back, and counting stays off by default, which item 894 follows. F24, "Item 728's clauses for counting over definitions".

- **894.** A counting run of the disjunctive rules without the root orders its number restrictions by entailment, using a fixed rule. Each minimum in a positive position gets a name, the run tells itself that `≥m r.F` entails `≥n s.G` when `m ≥ n`, `r ⊑ s` and `F ⊑ G` are told and that it contradicts `≤k s.G` when `m > k`, and a context that holds a minimum makes no witnesses for a minimum that it entails. With it ore_ont_6952 and ore_ont_10140 of the ORE 2015 DL sample classify with counting and give HermiT's and Konclude's taxonomies, 6.3 and 6.5 times faster than Konclude 0.7.0 on four threads on `atlas`, and the fixture `shq-041` finishes. The item's changes to the rules of the calculus, the cases of a union filler and the merge of successor terms, and two other changes to the clause set, shared names and named negative existential restrictions, made no file classify and are recorded in PERFORMANCE-EXPERIMENTS.md. ore_ont_6485 still passes the bound and its classification with counting requested takes 1.28 times as long with the order, 157 ms against 123 ms on one thread, which item 896 follows with the default of counting, and item 897 repairs a maximum over a compound qualifier. F24, "The order between number restrictions".

- **897.** A counting run of the disjunctive rules gives the compound qualifier of a maximum cardinality of one or more, and of a minimum or exact cardinality of two or more in a negative position, a name of its own, `P ⊓ Q ⊑ N` for an intersection and `F ⊑ ∀s⁻.N` for `∃s.F`, or `∃s.F ⊑ N` in a rooted run, so that a neighbour derives the qualifier and is counted. The ORE 2015 DL development set keeps its taxonomies. Counting those neighbours costs work on ontologies with such qualifiers, and of the generated fixtures `shiq-038` derives 815,758 conclusions on one thread against 246,957 without the names, passes the default bound of 262,144 and classifies again without counting, which item 729 follows. A context that has processed 256 clauses gives way to the contexts it woke, which keeps a generated ontology whose successors have no model within the bound on one thread. F24, "Compound qualifiers of number restrictions".

- **727.** A run of the disjunctive rules that has a bound on its derived conclusions proceeds in steps. Such a run is one that counts, the run without counting that follows it past the bound, or a rooted run. A step activates the waiting contexts on the workers and delivers their messages at its end in a fixed order, and the bound is compared between steps, so the run derives the same conclusions and answers in full or falls back in the same way on every number of threads, and it does not repeat a failed attempt on one thread. A run without the bound keeps the driver without steps, as does every run with the field set to false. On `atlas` on four threads the two ORE 2015 DL files that finish with counting take 4.0 and 4.9% longer in steps and the three whose attempt fails take 1.3 to 2.6 times less. On one thread the fallback of ore_ont_14817 takes 10 s in steps against 132 s without them. Item 950 follows the cost of the steps, and item 951 the one thread that rooted and eager runs take with them. F24, "Steps for a bound that every schedule shares".

- **812.** A Boat worker's local Boxington store now lives in `~/.local/share/mbx-cache`, which the provider's stop snapshot keeps, and every job names it with `MBX_CACHE_DIR`. After a normal stop and a resume onto a new machine, the store came back unchanged with about 5 GiB of objects and a 5 GiB managed target, and a rebuild of the server at its stable path took 259 seconds with no misses and gave the same binary, against about 29 minutes for a cold build. Admission refuses a resumed worker until the provider reports its files restored, since a build that ran during the restore failed when its registry sources changed under the compiler. Keeping the saved files under the provider's restore limit is item 858. [Remote executors](docs/REMOTE-EXECUTORS.md)

- **817.** On atlas, the small OWL 2 RL and RDFS steps of `lubm keep` on 100 universities ran within 0.98 to 1.08 of the build before item 798, inside their spread, with equal inferred counts at every step, so the bounded deletion adds no measurable cost to small updates.

- **801.** On a warm Boat worker, a rebuild of an unchanged commit at its stable path takes about 2 minutes with no store misses and gives the same binary, and a repeated screen of two revisions with the worker's own binaries takes 280 seconds from start to results, against a 271-second instance lifetime for the same screen on Namespace. A one-file server rebuild takes about 17 minutes, and the first build after a resume starts from an empty store because the snapshot does not keep it (items 812 and 814). Local screen builds need the stable path too (item 813). [Remote executors](docs/REMOTE-EXECUTORS.md)

- **788.** The metadata probe also accepts a stat-only status that has cleared before its own listing. The helper's status hash must equal that of ` M` lines of tracked symbolic links whose index entry and worktree target match HEAD, and a later observation must equal the recording or be stat-only by its own listing. Any other drift on a reread is refused. [Boat package](scripts/boat/README.md#refusal-records-and-the-diagnostic-hold)

- **802.** A resume answered `accepted` with the status `running` counts as acknowledged when the worker was stopped just before it and its first running state shows the lifetime this resume requested. Any other running reply stays uncertain and the worker is stopped. [Boat package](scripts/boat/README.md#qualification-and-source-binding)

- **46.** Notifications go to webhook, ntfy and email channels, each with its own queue, through routes from event types. Failed background backups, verifications and GCs and pending memory reviews raise events, and the server page manages channels and routes. The repository refresh event and the overdue rule for a policy that has never succeeded are item 785.

- **789.** A remote build moves its source to a stable path named by the commit and its cargo flags while it holds the host's heavy lock, so a rebuild of an unchanged commit finds its own Boxington predictions. A rebuild at a new path would follow another revision's predictions, recompile about ten crates and give a different binary. A Boat screen reuses a cached binary only when the same worker built it, and a Boat write screen keys its entries by worker. [Remote executors](docs/REMOTE-EXECUTORS.md#source-results-and-cleanup)

- **790.** A remote build runs detached in its named scope and survives a dropped connection. The caller polls it, every remote step is retried within bounds without starting a second build, a cancellation fences later starts, and the host enforces an absolute expiry that ends the build before the closure watch's lead. A Boat screen's units get the same expiry. [Remote executors](docs/REMOTE-EXECUTORS.md#source-results-and-cleanup)

- **776.** The closure watch and `boat:finish` accept a guard unit that systemd collected after its clean exit, using the receipt the guard writes with its own invocation and boot as its last act, and still refuse a replaced, signalled or failed guard. [Boat package](scripts/boat/README.md#closure-and-normal-stop)

- **777.** A resume's outcome keeps a bounded summary of the provider's reply, with its size, line count, parse form, known key names and the acknowledgement fields from fixed word sets, including a reply that times out. [Boat package](scripts/boat/README.md#qualification-and-source-binding)

- **778.** A metadata source drift keeps up to 200 status lines with their kind, size and mode, and the size and mode of the index entries of the first 20 tracked paths among them. The intermittent status change on the startup checkout is the ` M` line of its only symbolic link, whose size differs from its index entry, and the probe accepts that case when the link's target matches HEAD. [Boat package](scripts/boat/README.md#refusal-records-and-the-diagnostic-hold)

- **773.** The binding workflows and the server candidate build run Boxington in local mode with no remote cache and no OIDC token, as `ci.yml` does. The runner-built JVM natives and Node addon keep their dependencies in `Swatinem/rust-cache`, and the main-push jobs save Boxington's object store for each commit through `actions/cache`. Items 774 and 775 follow up on the Node addon's reuse and the cache budget. [DEVELOPMENT](docs/DEVELOPMENT.md#caches)

- **760.** Normal CI and batch gates retain each selected nextest profile’s JUnit report and managed-target metadata under the original target lease. The retained manifest distinguishes test results from retention failures, and verification checks the retained bytes without compiler targets. [DEVELOPMENT](docs/DEVELOPMENT.md#batch-gate)

- **758.** Server builds without ontology retain its registered HTTP routes with an explicit `501` response. GraphRAG authorization tests keep stored-answer visibility coverage without MCP, and the optional-feature test and lint sets include reasoning with authentication. [DEVELOPMENT](docs/DEVELOPMENT.md#feature-builds-and-cited-paths)

- **633.** Web UI design review. Every page follows one layout, checked at large, medium and phone widths in both themes against the mock and a real server. A page has one row of tabs, a page head with its buttons level with the title and a More menu for those that do not fit, and counts as one row of chips. The rail separates Browse, the reader, from a Workbench group of editors, with Similar, Memory, Datasets and an Admin group. Browse term pages lead with every definition, comment and note under its predicate, show the frame in Manchester syntax in an Axioms card, and read in two balanced columns. Edit previews and history show change sets as blocks named by labels, the Prefixed and Full IRI switch applies everywhere, Memory shows facts as cards with their provenance and a timeline of replaced values, a dataset's communities draw as a treemap, and every screenshot in `docs/images` was regenerated. [Web UI](docs/visualization/README.md#web-ui)

- **631.** Command palette. `Ctrl+K` or `Cmd+K` opens the top bar's search as a palette with recent picks, the open page's commands and the pages, and a query searches entities, commands, pages, datasets, branches and saved queries. The prefixes `>`, `@`, `#` and `?` and their chips show one kind, pages register commands with a shortcut and an `active` predicate through `useCommands`, and `/` focuses a page's own search where it has one. [Web UI](docs/visualization/README.md#app-shell)

- **632.** Web UI shell and design system. Every page shares a top bar with the dataset switcher, an entity search that `Ctrl+K`, `Cmd+K` and `/` focus and that item 631 extends through `launcher.register`, and a rail that shows icons at medium width and becomes a drawer on a phone, where the search expands over the bar. Light and dark tokens meet WCAG AA contrast, the pages share panels, buttons, count badges, tables, form rows and equal-height list and detail panes, and the ontology editor's trees show labels on ontologies larger than its axiom listing. [Web UI](docs/visualization/README.md#app-shell)

- **636.** `sparkles ontology materialize`. It asserts the direct superclasses `ObjectSomeValuesFrom(p C)` for the properties of `--term` and `--term-file`, or every property, with ROBOT 1.9.11's options, validation and exit statuses, from a file or a database and in chains with the other ROBOT-compatible commands. Its outputs equal ROBOT's on GO with part of and ChEBI lite with has role. [Reasoning](docs/reasoning/owl-classification.md#owl-2-ontologies)

- **606.** HermiT on the benchmark host. HermiT 1.4.5.519 classifies GO in 29 s, ChEBI lite in 112 s and the largest ORE 2015 EL ontologies in 30 to 525 s on forge, with taxonomies equal to the classifier's except for the 7 GO edges that come from GO's inverse property, which Konclude gives too.

- **604.** ROBOT workflow parity and more reference reasoners. ROBOT, ELK, HermiT, Whelk and Konclude are flake packages from checksum-pinned releases that `scripts/elk-compare/elk.sh` runs. Konclude agrees with the classifier on the 298 ORE ontologies and ChEBI lite, Whelk agrees on ChEBI lite and 296 of them, differs on one and exceeded its memory cap on another, ROBOT's reason, reduce, relax and materialize assert the classifier's hierarchy on GO and ChEBI lite, and on forge the classifier is ahead of Konclude everywhere and `sparkles ontology classify` runs 3.1 to 3.3 times as fast as `robot reason`.

- **566.** Faster batch gates. The gate selects its checks from the batch's diff and runs them with the task cache, a nightly gate runs every check on `origin/main`, the conformance half goes to a second gate host when one is free, the compile jobs follow each host's memory, the W3C suite runs its tests in parallel, the binding checks key their cache on the crates the bindings compile, and seven more slow tests run in parallel parts. [DEVELOPMENT](docs/DEVELOPMENT.md#checks-a-batch-selects)

- **562.** Faster test and gate iteration. The four longest tests run as one test per configuration, `mise run test:partitioned` runs the nextest suite in shares on several machines from one archive with a coverage check, `scripts/ci.sh --changed` narrows a lane's checks to the packages its change can affect, known flaky tests get visible retries, `scripts/premerge.sh` checks generated and copied files before a gate, `bench:nsc` reruns its flagged queries, and the gate driver checks free disk before it starts. [DEVELOPMENT](docs/DEVELOPMENT.md#partitioned-test-runs)

- **553.** Concurrent `mise run bench:nsc` runs of one commit, which build in private source directories under a lock per cache entry, so the second run waits and reuses the first build. [BENCHMARKING](docs/BENCHMARKING.md)

- **109.** `order-by-full` with one codegen unit for sparkles-core, which runs the same instructions and keeps the setting. [Benchmarking](docs/BENCHMARKING.md#release-build-settings)

- **181.** Compiler provenance in the Namespace query screen. [Benchmarking](docs/BENCHMARKING.md#query-screens)

- **182.** `subquery-agg` after the U02 forms, U11 Phase 3 and item 94 merges, which forge measured unchanged. [Benchmarking](docs/BENCHMARKING.md#query-screens)

- **433.** A FILTER over two variables of different UNION branches keeps the rows that a later pattern of the group completes. [Querying](docs/querying/README.md#standards-conformance)

- **434.** A FILTER on a variable that `VALUES … { UNDEF }` leaves unbound keeps the rows that a later property path binds. [Querying](docs/querying/README.md#standards-conformance)
