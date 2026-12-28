# F19: Mapping languages and virtual graphs — Delivery record

Current delivery status is summarized in the [landing page](README.md).
The [design Outcome overview](SPEC.md#outcome) links the supported scope to this record.
The recorded dates and measurements below describe their original delivery stages.

## Historical opening status

> **Status:** implemented in part, most of Phase 1.
>
> **Phases:** Materialized R2RML, RML and YARRRML loading over CSV, TSV, JSON, local
> Parquet and SQLite, CSVW key checks, Tarql templates and stored mappings are available.
> PostgreSQL and DuckDB sources, some mapping expressions and administration surfaces
> remain. Phase 2's virtual SQL, Parquet and Iceberg graphs remain planned.
>
> **User docs:** [Mappings](../../API.md#stored-mappings),
> [usage](../../USAGE.md#mappings-r2rml-rml-and-yarrrml) and
> [features](../../storage/README.md#storage-and-indexes).
>
> This is the design as written before implementation. The [Outcome](SPEC.md#outcome) records
> what shipped and the remaining work.

## Outcome

Stored HTTP writes enter the task queue when the caller can follow the task. The
request waits ten seconds before returning a task. Short runs also appear in the
queue. Progress covers conversion, loading and recording the counts. PostgreSQL and
DuckDB sources remain under item 230. Virtual graphs
are item 43.

A mapping task records the identity of the caller that started it and a key of what
that caller could read and write through uploads. The starter follows and cancels its
own task while both still match and the branch is the same incarnation, even when its
grants cover only some graphs. No other task becomes visible to it, and the task holds
only the counts that the run's response also gives. A caller without an identity, such
as an anonymous one, cannot be told apart from another, so its run stays synchronous
unless it reads the whole branch. Previews always stay synchronous.

A run captures the branch's name, id and rename epoch together with the caller's grants
under that name. It checks them before it reads the dataset and again inside the commit,
where the authority fence and the branch metadata gate keep them unchanged until the
commit is published. The task records the same rename epoch, so a branch that was renamed
away and back also ends the starter's access to the task.

* **Web UI.** The Mappings page of section 8 is a page of the Workbench,
  `/ui/workbench/mappings`, and not a tab of the dataset's settings, because it needs the
  editor's room and a branch selector. It lists the mappings, edits them in Turtle and YAML
  modes, and always previews a run before it commits. The run names the previewed version and
  sends the previewed head in `If-Match`, in both write modes, and a preview whose headers do
  not confirm its own head cannot be run. The catalogue keeps one `lastRun`, so the page reads
  earlier runs from the commit messages `mapping NAME (version V)` of the selected branch, and
  appends a note to that message instead of replacing it. Runs with another message and runs
  without a commit are missing from that list. The code is `ui/src/lib/mappings.ts`,
  `mapping-run.svelte.ts` and `mappings-page.svelte.ts`, with Vitest tests beside them.
* **Engine.** `crates/sparkles-mapping/src/mapping/` holds the model of §3.1 (`model.rs`),
  the R2RML, rml.io and RML-Core reader (`rdf.rs`), the YARRRML translator
  (`yarrrml.rs`, over `yaml-rust2`), R2RML string templates with the IRI-safe encoding
  and RML-Core's URI-safe one (`template.rs`), a JSONPath subset of RFC 9535
  (`jsonpath.rs`), the functions (`functions.rs`), the plan and the term generation
  (`exec.rs`) and the sources (`source/`). `sparkles::mapping::write` streams quads to
  any writer, and `to_nquads_file` writes them to a temporary N-Quads file that the
  loader then reads as one source, so a failed run commits nothing.
* **Sources.** Each source is read once for all the triples maps that share it, row by
  row through a callback. CSV and TSV go through C05's reader and dialects, and a CSVW
  description named `FILE-metadata.json` next to the file gives the columns datatypes and
  null values. JSON is parsed whole up to `--max-json-mb` (512 MiB by default), and JSON
  Lines is read a line at a time. Parquet is read a row group at a time through the
  `parquet` crate's record API, without Arrow, behind the `mapping-parquet` cargo
  feature. SQLite is read through `rusqlite` with the bundled SQLite, behind the
  `mapping-sqlite` feature, opened read-only with `query_only` set and a progress
  handler that stops a statement at the deadline or on cancellation. Both features are
  in the server's default build and in the `full` feature of the `sparkles` crate. The
  Python wheel leaves them out.
* **Natural types.** Values keep the types their source gives, as R2RML's natural
  mapping says. SQLite columns take theirs from the declared type, Parquet from the
  physical and logical types, JSON from the value, and CSV from the CSVW description.
  Decimals are written in canonical form (`5.0`), and doubles in R2RML's (`8.025E1`).
* **Joins.** A referencing object map whose child and parent read the same rows joins
  within the row. Two SQLite tables of one connection join in one statement, `SELECT …
  FROM (child) AS c JOIN (parent) AS p ON …`, which `sparkles map check` prints. Any
  other join reads the parent into a hash table charged to the run's memory budget, and
  past the budget the run fails with the join's name and the parent's row count. The
  command line runs without a budget, and the server charges the query memory budget.
* **Functions.** RML function maps and YARRRML `function` entries support 84 function names.
  28 are GREL and IDLab functions, with the IRIs and parameter predicates of their
  published FnO descriptions. The other 56 use `urn:x-sparkles:fn:KEYWORD` and
  `argN` parameters. They cover every SPARQL 1.1 function written as a call and the
  SPARQL 1.2 functions `STRLANGDIR`, `LANGDIR`, `hasLANG` and `hasLANGDIR`.
  `ISURI` and `URI` are aliases of `ISIRI` and `IRI`. `EXISTS` takes a graph pattern
  and has no function map. `IF` and `COALESCE` preserve the RDF term of the selected
  argument, including its datatype or language tag. `DATATYPE` returns an IRI. An
  unknown function fails when the mapping is read and suggests a CONSTRUCT template.
  `sparkles map check --functions` lists them.
* **Run context.** `RunContext` in `functions.rs` holds the time and a random seed of one
  run. `RAND`, `UUID` and `STRUUID` digest the seed with the call's position in the
  mapping, the source and the row number, so a parent's subject read again for a join has
  the same value. `BNODE` labels its nodes from the same numbers. Each key of a join
  condition is a position of its own, so two independent calls never match. A join whose subject,
  predicate or graph on either side uses one of these functions is not pushed into SQL,
  for the reason given below for a blank node per row. A function that gives a blank node
  in a term map of IRIs fails with a message that names the term type.
* **Command line.** `sparkles map run`, `check`, `convert` and `draft` follow §2.1, and
  `put`, `get`, `list`, `delete` and `run` manage the mappings stored with a database
  (`--loc`) or on a server (`--server` and `--dataset`). `sparkles load --mapping` takes
  every mapping kind, with `--source`, `--connection`, `--csvw-mode`, `--csvw-check`,
  `--lookup` and `--max-json-mb`. `sparkles csv convert` takes the CSVW options and
  leaves engine mappings to `sparkles map run`.
* `sparkles map render FILE` renders a mapping to RDF without opening a Sparkles store.
  `sparkles map apply NAME` runs a stored mapping with `--loc DIR` or with both
  `--server URL` and `--dataset NAME`. For `map apply`, `--dry-run` requires a local
  store and reports generated rows and quads without submitting a write. The two commands
  share the corresponding execution paths of `sparkles map run`, which remains
  available with its original syntax. The [usage guide](../../USAGE.md#mappings-r2rml-rml-and-yarrrml)
  documents the target and input options.
* **CSVW.** `tabular::Options.standard` adds the table group, table and row
  descriptions of §6.1, and the metadata's notes and common properties as RDF, where a
  node object becomes a blank node and a value object keeps its datatype or language. `tabular::KeyRegistry` keeps the primary and foreign key values of a load
  within its budget, and `tabular::key_order` orders the tables by their foreign keys,
  so each referencing table is checked in one pass after the tables it references. A
  cycle of foreign keys or a reference to a table the load lacks fails before anything
  is read. `tabular::Options.lenient` and `tabular::csvw::parse_with` apply CSVW's
  processing rules, where a property or cell that does not conform produces a warning and
  takes its default and a cell that does not match its datatype stays a plain string. The
  default stays strict. The converter also checks UAX 35 number patterns, date, time and
  `dateTime` bounds, binary lengths in octets and `rowTitles`, reads a `tableSchema` or
  schema reference given as a URL, and lets a table's foreign key reference the table
  itself.
* **CSVW conformance.** `testsuite/csvw/` holds the 270 RDF tests of the W3C CSVW test
  suite at commit b3f461db0e86a68c019bc1f912e86f3555907e34, and
  `crates/sparkles-mapping/tests/csvw_conformance.rs` runs them in minimal and standard
  mode with `mise run test:csvw`. All 270 pass, which include 136 tests that expect warnings and 58 negative tests.
  The harness locates metadata by the suite's rules and reads it leniently, and it
  checks that a test that expects warnings reports some and that the others report none.
  The suite needs no excluded test.
* **Templates.** `tarql:expandPrefix` and `tarql:expandPrefixedName` resolve prefixes
  of the template, then those of the dataset. A file may hold several CONSTRUCT
  queries, and each runs for every batch. `apf:strSplit` is tested in a template. A
  lookup reads the snapshot of the head when the conversion starts, under the caller's
  view, and the table's report gives `lookupCommit`.
* **Stored mappings and the server.** `crates/sparkles-core/src/stored_mappings.rs`
  keeps `mappings.json`, format 1 in `formats::SETTINGS`, which a reader refuses when it
  is newer. Clones and backups copy it. The routes of §2.2 are in
  `crates/sparkles-server/src/http/mappings.rs`, the Graph Store's table bodies in
  `http/gsp_csv.rs`, and the `connections` settings kind in `settings/connections.rs`.
  A stored run in replace mode replaces every graph its constant graph maps name in one
  commit. Runs without template lookups use `ReplaceTarget::Graphs`. The library
  has `Dataset::mappings`, `StoredMappings::run` and `Dataset::run_mapping`, and Python
  has `Dataset.mappings` and `Dataset.run_mapping`. The JVM and Node.js bindings also
  expose stored mapping handles and direct mapping runs. Their default builds do not
  enable SQLite or Parquet sources. Native Rust `Dataset::run_mapping_with` accepts
  complete `WriteOptions` through conversion and the final load, and
  `StoredMappings::run` applies the cancellation sources and deadline of its write
  options to conversion in the same way. The JVM and Node.js direct runs call
  `run_mapping_with`, and their stored runs pass the operation's cancellation and
  absolute deadline as write options. The original `run_mapping` signature and
  exhaustive `RunOptions` constructions remain compatible, and the opaque callback
  retains its conversion-only scope. Python passes a cancellation token and an
  absolute deadline to direct and stored mapping runs. Ctrl-C also interrupts a run.

Decisions this spec left open, made during implementation:

* The command line parses a mapping file with the file's URL as the base of its own
  relative IRIs, and stored and uploaded mappings with `urn:x-sparkles:mapping`. Only a
  document's `@base`, a triples map's `rml:baseIRI` or `--base` sets the base of
  generated IRIs. A triples map's `rml:baseIRI` wins, as RML-Core requires, and
  `--base` wins over the document's `@base`.
* An R2RML logical table reads the default connection, which is the only connection or
  the one named `default`. `convert` prints that connection as
  `urn:x-sparkles:connection:default`.
* `convert` writes every property of a CSVW dialect that a mapping can hold, the JSON
  Lines and Parquet reference formulations and each triples map's `rml:baseIRI`. RML has
  one formulation for CSV and TSV, so a TSV source whose file name does not say so gets
  its delimiter and quote as a dialect. R2RML has no base IRI, so `--to r2rml` refuses a
  triples map that sets one.
* A `d2rq:Database` names a connection by its `d2rq:jdbcDSN`, which a connection's
  `jdbcDsn` declares, and a mapping that carries `d2rq:username` or `d2rq:password` is
  refused, since a mapping never holds credentials.
* The `connections` kind holds one member, `connections`, the object of §4.4, so that it
  merges and locks as the channels of `notifications` do. A SQLite path must be
  absolute.
* YARRRML's join parameters are `str1` for the child and `str2` for the parent, or the
  `s` and `o` of a three-element list. A source list or a subject list expands into one
  triples map per entry. `a` takes IRIs, and the predefined prefixes of the YARRRML
  specification apply.
* The blank node label of a value is `m` and the value escaped, so equal values give one
  node within a run. A blank node subject map without a value gives a new node per row,
  labelled by its triples map and the row's number in its source. A join that reads the
  parent's subject again gets the same node. A hash join reads the parent's source with
  the same statement as the parent's own scan, so both reads see the rows in the same
  order. Such a join is never pushed into SQL, whose joined rows have no row number of
  the parent's source, so two SQL tables whose join has a blank node per row on either
  side join in memory, comparing values as strings rather than with the database's
  collation.
* A term map generates at most 100,000 values for one row, and a join probes or indexes
  at most 100,000 key combinations for one row. Multi-valued JSON references multiply,
  and past the bound the run fails with the triples map and the row. Term maps nest at
  most 32 deep through datatype, language and function maps, so a term map that refers
  to itself fails when the mapping is read.
* A triples map whose graph maps generate no graph for a row generates no triple for
  that row. The default graph applies only when no graph map is declared.
* An event parser reads each JSON document or JSON Lines record once. The tree
  keeps one owned spelling per numeric token so the input buffer can be released
  before selection. The spelling determines the integer, decimal or double
  datatype. JSONPath compares decimal digits and exponents exactly.
* In CSVW standard mode the tables of one load are written into one N-Triples file, so
  a table group without an `@id` is one blank node for all its tables.
* Stored template runs preserve dataset blank nodes from CONSTRUCT lookups.
  Only server-generated spools supply these labels. New template nodes still
  receive file-local identities. Memory admission precedes encoding. A failed
  or cancelled load rolls back new terms and blank node IDs before publication.
  Replacement sorts quads in bounded runs that can spill to disk. The store
  applies small differences through its write-ahead log and rebuilds the
  generation for eligible large changes. Each input file needs a label map
  proportional to its distinct blank nodes.
* Uploads, Graph Store table bodies, `sparkles load --lookup` and Python's
  `Dataset.load(..., lookup=True)` keep the same identities through the ordinary load
  and replace paths. A `Source` carries an optional resolver, `stored_nodes`, which the
  callers set only for files their own template conversion wrote. The loader replaces
  each resolved label with one that no RDF syntax can write, so a client's file or a
  label inside a composite literal never reaches a stored node. The transactional path,
  the replace path and the bulk builder all refuse a node the store has not handed out.
  A source with a resolver is not staged before the writer lock, because the check needs
  the writer's allocation state. A Graph Store `DELETE` with a lookup removes triples
  whose blank nodes are all stored ones. The Node.js and JVM bindings have no table
  loader, so they have no lookup to extend.
* A Graph Store request's body is the file its mapping reads, named by `source=NAME` or
  the mapping's only file source. A `DELETE` with a body removes the mapped triples and
  cannot remove triples with new blank nodes. A request on the default graph refuses a
  mapping whose graph maps name a named graph.
* `POST /{ds}/upload` now honours `If-Match` for every upload, as §7.2 assumed it did.
* A run of a stored CSVW or template mapping on the server takes the tables as file
  parts. The library and the command line run stored R2RML, RML and YARRRML mappings,
  and load tables with CSVW and template mappings given as files.

Tests and conformance:

* The W3C R2RML test cases run on SQLite from `testsuite/mapping/r2rml`, vendored from
  `kg-construct/r2rml-test-cases-support` at commit 976098802e9b (2022-01-13) under the
  W3C Software and Document License and Apache-2.0. 59 of 62 pass. R2RMLTC0002f expects
  case-sensitive identifiers that SQLite does not have, R2RMLTC0015b expects a check of
  language tags against the subtag registry, and R2RMLTC0018a expects `CHAR` padding.
* The RML-Core test cases with JSON and CSV sources run from `testsuite/mapping/rml-core`,
  vendored from `kg-construct/rml-core` at commit 82ab28d46803 (2026-04-20) under
  CC-BY-4.0. 75 of 76 pass. RMLTC0027b expects IRIs with spaces, which oxrdf refuses and the
  expected N-Quads cannot even express. Join conditions accept RML-Core expression maps
  (`rml:childMap` and `rml:parentMap` with a reference, constant, template or function),
  which compare as strings, and RMLTC0030b to RMLTC0030f pass. A join with an expression
  map runs in memory, and the `rml:UnsafeIRI` term type inserts template values as they
  are and refuses a result that is not a valid IRI.
* `crates/sparkles-mapping/src/mapping/tests.rs` covers A1 to A6 on SQLite, CSV, JSON and
  Parquet, conversion round trips, refusals, functions and a 200,000-row run that
  streams. `tabular/tests.rs` covers A7 to A9. `tests/cli_map.rs` runs the command line,
  `http/router_tests/mappings.rs` covers the routes, A11 and the `connections` kind, and
  `crates/sparkles-py/tests/test_mappings.py` covers Python. The Node administration
  and JVM structured administration tests cover mapping revisions, runs and refusals.
  `crates/sparkles/tests/integration/mapping_stored_control.rs` checks that a cancelled or expired
  stored run refuses before conversion in add and replace modes, that a stop during
  conversion takes effect at the next conversion checkpoint and commits nothing, and
  that an unstopped run publishes and records its run.
  The Node administration tests check that the native timeout reaches the write
  options of both mapping runs, that the package timeout refuses both runs without a
  commit, and that both runs time out at writer admission while another transaction
  holds the writer.
  `crates/sparkles/tests/integration/mapping_native_control.rs` covers native conversion checks
  and bounds, every supplied cancellation source, actual final writer waits and
  unchanged state on refusal. Writer-acquisition and committed callbacks latch the
  exact phases for cancellation and deadline checks. The native tests retain
  preconditions, graph authority, previews, commit messages, old exhaustive option
  literals and successful receipts after publication.
* The CSVW processing rules for a problem in the metadata or in a cell are available to
  the library only. The `sparkles csv`, `sparkles load` and upload entry points read
  metadata and cells strictly, which is roadmap item 450.

Measurements:

* On 2026-10-24 on atlas, an Intel i5-13500 shared with other work, a YARRRML mapping
  of a 1,000,000-row CSV table with four columns wrote the same 4,000,000 triples as
  C05's default mapping in 1.61 s against 2.81 s, with peaks of 41 MB and 39 MB. Loaded
  into a new database, the mapping took 2.88 s and the C05 conversion 4.12 s. Each figure
  is the median of three rounds of the release binary. The mapping is faster, so no
  follow-up item was needed.
* A Parquet file of 10,000,000 rows and two columns, 227 MB, mapped to 20,000,000
  triples in 11.6 s with a peak of 46 MB, read one row group at a time.

The A10 refresh, the R2RML cases on PostgreSQL and the BSBM comparison wait for the
PostgreSQL source and Phase 2.

### Scope changes

**OWL 2 QL rewriting over virtual graphs.** The non-goal in §1 of the spec excluded ontology-based query rewriting over virtual graphs, as Ontop does, and left reasoning to C08 and F17. OWL 2 QL rewriting over virtual graphs is now planned at low priority under [ROADMAP](../../ROADMAP.md) item 465 in this spec's Roadmap follow-ups.

### Roadmap follow-ups

#### Interop and query surfaces workstream

These phases belong to [ROADMAP](../../ROADMAP.md) item 465, the interop and query surfaces workstream. Each phase gets its own numbered item when it is ready to start.

**Arrow IPC and Flight results, ADBC and Parquet export.** Return SELECT results as Arrow IPC or over Flight, ship an ADBC driver and export results and graphs as Parquet. The Python package exports SELECT results as [Arrow streams](../../USAGE.md#arrow-export). The server's result formats are JSON, XML, CSV, TSV and RDF syntaxes only. Analytics users need columnar transfer.

**DuckDB extension or embedded pushdown.** Offer a DuckDB extension that queries Sparkles, or push virtual-graph subqueries into embedded DuckDB. Item 230 adds DuckDB only as a materialized mapping source. It depends on items 43 and 230.

**Refine-style grid and reconciliation service.** Add a tabular grid with facets, clustering, GREL transforms and preview, and serve the W3C Reconciliation API over the full-text and vector indexes. OpenRefine and Ontotext Refine users work this way. It depends on item 233.

**CSV and TSV in place in virtual graphs.** Add CSV and TSV to the virtual-graph source list. Item 43 names SQL, Parquet and Iceberg only. It depends on item 43.

**Ontology rewriting over virtual graphs.** Rewrite OWL 2 QL queries over virtual graphs as Ontop does. Item 43 targets plain virtual graphs. It depends on items 19 and 43.
