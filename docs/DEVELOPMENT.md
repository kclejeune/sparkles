# Development

This guide covers building Sparkles from source, everyday mise tasks, test and conformance
suites, language bindings, CI, batch gates, releases, Nix builds and third-party licenses.
See [USAGE.md](USAGE.md) for operating the binary, [ui/README.md](../ui/README.md) for UI
development, [specs/README.md](specs/README.md) for feature designs,
[AGENTS.md](../AGENTS.md) for contributor house rules, and [ROADMAP.md](ROADMAP.md) for
work priorities.

Sparkles is experimental. The on-disk format, HTTP API, CLI and Rust API may change
between commits without a migration path.

| Goal | Command |
|---|---|
| Build UI and release server | `mise run build` |
| Fast iteration gate (format, lints, API check, Rust tests) | `mise run ci:fast` |
| Narrowed fast gate for current branch changes | `scripts/ci.sh --fast --changed origin/main` |
| Full local CI gate (Rust, UI, Python, JVM, Node, licenses) | `mise run ci` |
| W3C SPARQL, SHACL and ShEx conformance suites | `mise run test:w3c`, `test:shacl`, `test:shex` |
| Format Rust, UI and JS sources | `mise run fmt` |

* [Project layout](#project-layout)
* [Building from source](#building-from-source)
* [mise tasks](#mise-tasks)
* [Git hooks](#git-hooks)
* [Testing](#testing)
* [Language bindings](#language-bindings)
* [Rust HTTP client models](#rust-http-client-models)
* [Benchmark scripts](#benchmark-scripts)
* [Batch gate](#batch-gate)
* [Continuous integration](#continuous-integration)
* [Releases](#releases)
* [Engineering invariants](#engineering-invariants)
* [Nix](#nix)
* [Third-party licenses](#third-party-licenses)
* [API compatibility](#api-compatibility)

## Project layout

[ARCHITECTURE.md](ARCHITECTURE.md) explains how these components fit together.

| Path | Role | Jena analogue |
|---|---|---|
| `crates/sparkles-core` | Engine: IDs, vocabulary, indexes, bulk builder, MVCC store, WAL, SPARQL and derived-index lifecycles | jena-core, jena-arq, jena-tdb2 |
| `crates/sparkles-io` | RDF/SPARQL syntax registry, compression codecs, nesting guards, Jena binary/XML formats and parallel/streaming RDF I/O | jena-arq RIOT |
| `crates/sparkles` | Application library: `Dataset`, `Catalog`, admin handles, transport-free `AgentMemory`, `TxnWorker`, canonical `ErrorCategory` and query builder | jena-querybuilder, in-process RDFConnection |
| `crates/sparkles-binding-support` | Shared exports, live events and services for Python, JVM and Node.js bindings | — |
| `crates/sparkles-server` | `sparkles` CLI, web UI embedding and full HTTP router assembly | jena-fuseki2, jena-cmds |
| `crates/sparkles-http` | HTTP router, middleware, SPARQL Protocol, Graph Store Protocol and Fuseki admin endpoints | jena-fuseki2 |
| `crates/sparkles-runtime` | Core server runtime state, auth, replication, backup, settings and observability | jena-fuseki2 |
| `crates/sparkles-mcp` | MCP server, tool adapters, wire schemas and memory CLI | — |
| `crates/sparkles-assist` | Document ingestion, GraphRAG, natural-language Ask and query Explain | — |
| `crates/sparkles-openapi` | OpenAPI 3.1 document builder, schemas and YAML emitter | — |
| `crates/sparkles-lsp` | Formatter CLI (`sparkles fmt`), linter CLI (`sparkles lint`) and language server (`sparkles lsp`) | — |
| `crates/sparkles-alloc` | mimalloc global allocator for the server, bindings and memory examples | — |
| `crates/sparkles-budget` | Cooperative cancellation, deadlines and query memory/work budgets | — |
| `crates/sparkles-geometry` | GeoSPARQL geometry model, WKT/GeoJSON/GML/KML codecs, CRS transforms, units, spatial operations and packed R-trees | jena-geosparql |
| `crates/sparkles-text` | Full-text language analyzers, Lucene query parser, highlighter, CJK dictionaries and multi-field BM25F engine | jena-text |
| `crates/sparkles-graph` | Whole-graph CSR representation and parallel graph algorithms | — |
| `crates/sparkles-incremental` | Incremental view maintenance, DBSP circuits and live queries | — |
| `crates/sparkles-schema` | Schema discovery, profiling, statistics, comparison, VoID export and shape drafting | — |
| `crates/sparkles-mapping` | R2RML, RML, YARRRML, CSVW and CONSTRUCT-template mapping engine and stored mappings catalog | — |
| `crates/sparkles-evidence` | Evidence input model, canonical hashing, deterministic preparation, settings and record/receipt encoding | — |
| `crates/sparkles-reasoner` | RDFS, OWL 2 RL and Jena rules via semi-naive forward chaining and demand derivation | jena-core `reasoner` |
| `crates/sparkles-shacl`, `crates/sparkles-shaclc`, `crates/sparkles-shex` | SHACL, SHACLC and ShEx validation over store snapshots | jena-shacl, jena-shex |
| `crates/sparkles-ontology` | OWL 2 structural axiom model, vocabulary, validation, functional-style reader and RDF forward writer | jena-ontapi |
| `crates/sparkles-owl` | OWL 2 RDF graph reverse mapping, EL/QL/RL/DL profile checks and concurrent EL, Horn-SHIQ and bounded DL classification | jena-ontapi |
| `crates/sparkles-backup` | Incremental, deduplicated backup repositories on filesystem or S3 (with optional encryption) | Fuseki `/$/backup` |
| `crates/sparkles-graphql` | GraphQL-to-SPARQL compiler and generated mutations | — |
| `crates/sparkles-cypher` | Read-only openCypher parser, compiler to SPARQL algebra and result shaper | — |
| `crates/sparkles-bolt` | Bolt 5 codec, state machine and connection driver for Neo4j clients | — |
| `crates/sparkles-fmt`, `crates/sparkles-fmt-wasm` | Formatter, linter and WebAssembly browser module | — |
| `crates/sparkles-embed`, `crates/sparkles-modelstore` | Local embedding runtime and managed model-file storage | — |
| `crates/sparkles-office`, `crates/sparkles-memory-import` | Office document conversion and coding-agent memory/transcript importers | — |
| `crates/sparkles-client` | Rust HTTP client for remote SPARQL endpoints | jena-rdfconnection (remote) |
| `crates/sparkles-py` | Python package (PyO3, separate Cargo workspace) | — |
| `crates/sparkles-ffi`, `jvm/` | JVM bindings and the C gate interface: UniFFI/JNI native library and Kotlin `sparkles-jena` SDK | jena-tdb2 `DatasetGraphTDB` |
| `crates/sparkles-node`, `js/` | Node-API addon, RDF/JS contracts and TypeScript engine and client packages | — |
| `vendor/spargebra` | Oxigraph's SPARQL parser, vendored with fixes ([PATCHED.md](../vendor/spargebra/PATCHED.md)) | ARQ grammar |
| `vendor/oxrdfxml` | Oxigraph's RDF/XML parser, vendored to write canonical XML literals ([PATCHED.md](../vendor/oxrdfxml/PATCHED.md)) | RIOT RDF/XML |
| `ui/` | SvelteKit web UI | jena-fuseki-ui |

## Building from source

```sh
pnpm -C ui install && pnpm -C ui build        # optional: the UI is embedded at compile time
mbx build --release
mbx run --release -p sparkles-server -- serve --data ./data --port 3030   # UI at http://localhost:3030/ui/
```

`rust-toolchain.toml` pins Rust and installs the `wasm32-unknown-unknown` target.
Run `mise install mr-boxington` once on each build host to install the default
compiler cache version. A compatible release may also be used. Check `mbx --version`
and ensure child Cargo calls use its matching shim. Use `mbx build`, `mbx check`, `mbx test` and `mbx nextest run`
directly. Mise tasks use `mbx` and wrap Cargo calls made by their child scripts
and build tools, including maturin. The same setup applies on atlas, forge, wally
and ephemeral build runners. Rustup continues to select the pinned Rust toolchain.

Boxington shares matching compiler outputs across projects and worktrees on each
host. Keep its default cache directory rather than assigning one per checkout.
Boxington manages each worktree's default target directory and leaves a `target`
symlink in the checkout. Matching restored outputs can share storage through
filesystem clones or hard links, while active Cargo targets and private incremental
state remain separate for each worktree. `target.views` is enabled by default.
Avoid `CARGO_TARGET_DIR` and `--target-dir` for ordinary worktree builds because
these overrides opt out. Binding tasks retain their explicit target paths so their
generated artifacts stay where the packaging scripts expect them.

CI logs, review reports and benchmark results live under `.artifacts`, outside
managed compiler targets. They remain available after the build or test command
exits and after Boxington collects its target. `mbx clean` leaves this evidence
alone. Existing explicit benchmark work directories remain supported.

Run `mise run cache:adopt` in an idle checkout to adopt its existing target without
discarding compiled outputs. Boxington skips directories that Cargo is using, and
existing target symlinks remain unchanged. `mise run cache:stats` reports storage,
and `mise run cache:gc:preview` previews collection without removing files. Do not
move targets of active validation jobs. Keep explicit isolated targets for controlled
benchmarks and binaries run after their build command exits, since those separate
processes do not hold Boxington's target lease unless the task helper wraps them. See the
[managed-target guide](https://mr-boxington.jdx.dev/managed-targets) for the placement
and collection rules.

Boxington collects a whole managed target at once, including a live checkout's target,
when targets exceed their size budget or free disk falls below `gc.min_free_size`. Only
an active `mbx` target lease protects a target, so consecutive `mbx` commands leave a gap
where background collection can remove build outputs such as
`target/release/libsparkles_ffi.so` or `target/jvm/uniffi`.

`scripts/ci.sh` closes that gap by holding `mbx sparkles-task` across preparation and all
checks until the script exits, including on batch-gate hosts. Tasks that consume a build
also build inside their own lease: `jvm:test`, `jvm:build` and `jvm:sample` run
`scripts/jvm-native.sh` first. `node:test:client` and `ui:e2e` build the server. Benchmark and
screenshot tasks rebuild the release binary. Binding lint and test tasks that pass
`--target-dir target` also run under `mbx sparkles-task` so a fresh target is placed
beforehand instead of failing on a dangling `target` symlink. While a lease is held,
low-disk collection evicts shared cache objects rather than the active target, so a nearly
full disk can still run out of space mid-gate.

Scripts follow two rules that keep a collection from breaking them. Scratch output that
no compiler produces, such as logs, downloaded suites, test binaries built with plain
`rustc` and benchmark results, goes under `.artifacts` and never under `target`. A script
that runs a built binary after the build command has exited either runs inside
`mbx sparkles-task` or copies the binary out of the target first. The benchmark and probe
scripts do the second through `stage_binary` in `scripts/bench-tools.sh`, which copies a
binary that lies in the managed target to the run's work directory, as the query
screens stage theirs. A collection can also leave `target` as a link to a directory that
no longer exists, and a command that writes there then fails with "File exists" or "Not a
directory". Any `mbx` build places a fresh target, and so does `mbx sparkles-task -- true`.
`scripts/premerge.sh` runs that repair before its checks.

Each machine has its own cache.
GitHub Actions cache restoration is configured separately. See the
[Boxington setup guide](https://mr-boxington.jdx.dev/setup) for editor integration.
The wrapper preserves the existing linker selection. Linker and incremental
experiments must record their settings and use separate targets.

The formatter's WebAssembly module lets the UI format text in the page. It is optional.
`mise run ui:wasm` builds `crates/sparkles-fmt-wasm` into `ui/src/lib/wasm/`, which is
git-ignored, and later UI builds keep it up to date. Without the module, the UI formats
through `POST /$/format`. The Nix packages and the Docker image always build it in. See
[ui/README.md](../ui/README.md#formatting-in-the-browser).

The `Dockerfile` builds the module, the UI and the release binary in stages, without
Node, pnpm or Rust on the host. `mise run docker:build` builds the image of
`compose.yaml`, and [USAGE.md](USAGE.md#docker) covers running it.

## mise tasks

[`mise.toml`](../mise.toml) pins Mr. Boxington, Node, pnpm, hyperfine, prek, shfmt,
shellcheck, Java 17 and Java 21 JDKs, Gradle and `cargo-nextest`. Its `hyperfine` is the
benchmark runners' timer because the Nix development shell does not provide one. Rust
comes from `rust-toolchain.toml`. Run `mise tasks` to list all tasks; common tasks are:

```sh
mise run build          # UI + release binary
mise run serve          # build, then serve ./data on :3030
mise run fmt            # cargo fmt + UI oxfmt + JS format (fmt:check for CI)
mise run lint           # clippy -D warnings + svelte-check
mise run lint:features  # clippy -D warnings over feature combinations (opt-in)
mise run test:features  # stripped-server compatibility matrix (opt-in)
mise run lint:shell     # formatting and ShellCheck for maintained shell scripts (in ci)
mise run lint:doc-paths # cited source paths and public entry-page doc links (in ci)
mise run api:check      # HTTP, CLI and library compatibility inventory and fixtures
mise run client:types:check # verify Rust client OpenAPI models are current (client:types regenerates)
mise run fmt:wasm       # clippy and node runtime tests for the formatter's wasm32 build (in ci)
mise run fmt:fuzz       # fuzz the formatter with cargo-fuzz (needs nightly; not in ci)
mise run office:fuzz    # fuzz the Office ingestion converter (needs nightly; not in ci)
mise run test           # all Rust tests with cargo-nextest, then doctests (test:cargo runs plain mbx test)
mise run test:bench-scripts # Python CI/gate/benchmark script tests and crash-harness tests (in ci)
mise run test:timing-cohort # wall-clock-sensitive host-timing tests on a dedicated idle worker
mise run test:flaky-guard   # repeat the residency and OWL marker diagnostics ten times without retries
mise run test:partitioned   # nextest tests built once and run in shares across machines
mise run ui:wasm        # formatter WebAssembly module for the UI (optional)
mise run ui:dev         # UI dev server proxying $SPARKLES_API (default http://localhost:3030)
mise run ui:mock        # mock API server for UI work without the Rust backend
mise run ui:test        # UI unit tests (Vitest)
mise run ui:e2e         # UI end-to-end tests (Playwright; Chromium from `nix develop`)
mise run ui:e2e:mock    # UI end-to-end tests against the mock backend
mise run ui:perf:gpu    # frame times of the embedding map on this host's GPU
mise run py:build       # Python wheel (crates/sparkles-py) into target/wheels with maturin
mise run py:sdist       # Python source distribution into target/wheels
mise run py:test        # build Python extension and run pytest suite (in ci, with py:lint)
mise run py:lock        # refresh crates/sparkles-py/Cargo.lock from Cargo.lock
mise run jvm:build      # sparkles-jena jar (jvm/sparkles-jena/build/libs) with native library
mise run jvm:test       # Jena contract tests and binding tests (in ci, with jvm:lint and jvm:rust-test)
mise run jvm:sample     # compile, test and run the Java sample (jvm/sample-java)
mise run jvm:lock       # refresh crates/sparkles-ffi/Cargo.lock from Cargo.lock
mise run jvm:nix-deps   # refresh nix/jvm-deps.json after Gradle dependencies change
mise run node:build     # host Node-API addon and TypeScript packages
mise run node:test      # Node runtime, protocol and lifecycle tests (in ci, with node:lint and node:client:check)
mise run ci             # default CI gate with per-task logs and summary (scripts/ci.sh)
mise run ci:fast        # fmt:check + lint:shell + lint:doc-paths + api:check + client:types:check + lint + test
mise run audit:advisories      # known advisories of the shipped lockfiles (network, no build, not in ci)
mise run doc            # API docs for the library crates
mise run openapi        # rewrite docs/openapi.json after an API change
mise run docs:screenshots      # regenerate docs/images screenshots (demo dataset + mock backend)
mise run docs:screenshots:mock # regenerate mock-backed screenshots without a release build
mise run docker:build   # build the Docker image of compose.yaml (not in ci)
mise run gen-data 1000000 .artifacts/bench-data/10m.nt
mise run bench          # Sparkles vs Fuseki, QLever, Fluree and Oxigraph (`bench 1000000 --runs 5` for 10.5M)
mise run bench:text     # full-text search: Sparkles vs Fuseki (jena-text) vs QLever
mise run bench:watdiv   # WatDiv 20 query templates at 11M triples
mise run bench:shacl 100000; mise run bench:reasoner 100000 owl-rl
mise run bench:shacl-write 100000 # 1-triple INSERT DATA latency with validation off / warn / reject
mise run bench:request-insn BASE_BIN TIP_BIN # per-request instruction counts on Linux
mise run bench:remote --executor boat:bx_ID --build-host boat:bx_ID origin/main HEAD # batch query screen on Boat
mise run licenses       # regenerate third-party notices after Cargo.lock or UI dependency changes (licenses:check)
```

## Git hooks

The Git hooks are defined in [`.pre-commit-config.yaml`](../.pre-commit-config.yaml) and
run with [prek](https://github.com/j178/prek). Plain `pre-commit` reads the same file. On
staged files, the hooks run:

* `cargo fmt`;
* oxfmt, the UI's formatter (a devDependency), on `ui/`;
* `nix fmt` (nixfmt, from the flake) on `*.nix`;
* shfmt and shellcheck on maintained shell scripts. Captured scripts under
  `docs/benchmarks/<category>/runs/` remain unchanged as benchmark evidence and are
  excluded from both checks and formatting hooks.

Run `mise run hooks:install` once per clone to install the hook. `mise run hooks:run`
runs every hook over the whole tree.

## Testing

```sh
mise run ci            # formatting, clippy, all workspace tests, UI, Python, JVM and JavaScript tests, license notices
mise run ci --exhaustive-features # the default gate plus optional-feature lint and compatibility tests
mise run ci:fast       # formatting, shell checks, doc paths/links, API & client-type checks, workspace clippy and Rust tests
mise run lint:features # clippy over feature combinations (opt-in)
mise run test:features # the stripped-server compatibility matrix (opt-in)
mise run test:w3c      # W3C SPARQL 1.0 / 1.1 query / 1.1 update / 1.2 suites, with a summary
mise run test:shacl    # W3C SHACL Core and SHACL-SPARQL suites, SHACL 1.2 list tests, SHACLC pairs
mise run test:shex     # shexTest: syntax, negative syntax and structure, representation, ShExR, validation
mise run test:owl      # W3C OWL 2 test cases: strict reads, round trips, DL, EL, QL and RL checks
mise run test:tck      # openCypher TCK: the read scenarios, with their listed exclusions
mise run test:bolt     # the official Neo4j drivers for Python, JavaScript, Go and Java against a real server
mise run test:csvw     # W3C CSV on the Web: the RDF tests, in minimal and standard mode
mise run test:jsonld   # W3C JSON-LD 1.1: expansion, compaction, flattening, RDF conversion and framing
mise run ui:e2e        # Playwright end-to-end tests against a real server
mise run test:jena-clients  # Apache Jena's own HTTP clients against a real server
```

`mise run ci` validates the default Linux server and the binding contracts. The
optional-feature lint and stripped-server tests run only when requested with
`--exhaustive-features` or their task names. This flag also adds those checks to a
named task selection or the fast gate.

`mise run ci` prepares the UI and TypeScript packages, then runs
the checks with the cheap ones first. It prints a line as each task passes or fails, and
it writes each task's output to `.artifacts/ci/logs/<task>.log`. While it runs,
`.artifacts/ci/summary.txt` shows which tasks are waiting, running, passed or failed, with
their times. Every task runs to the end, and the final summary repeats the last lines of
each failed task's log. `--fail-fast` stops after the first failure, `--jobs N` runs more
tasks at once, and naming tasks runs only those, as in `mise run ci lint test`. Only
one run at a time can use a checkout. `test`, `test:features`, `test:quickstart` and
`node:test:client` take turns whatever the `--jobs` value, because each links
`target/debug/sparkles` with different features. The `test` binary includes the
formatter's fault injection for its refused-output tests. A concurrent
`node:test:client` would replace it with a build without that feature.

The Rust-only checks are `fmt:rust:check` and `clippy`. The public `fmt:check` and
`lint` tasks also run the frontend checks. Fast CI keeps the Rust checks and runs
`lint:shell`, `lint:doc-paths` and `api:check` with their independent checks in
parallel when job slots are available. The individual tasks include `doc:paths`,
`doc:links`, `doc:style`, `api:fixtures`, `api:compat` and `api:parity`.

The checks run on every invocation. Boxington, Gradle and pnpm still reuse their own
cached work. The input lists in `mise.toml` include build profiles and test settings,
but installed modules, Git history and external suites can also affect the verdict.
Sparkles therefore disables mise pass replay and avoids timestamp markers for partial
builds and installs.

On macOS, `mise run test` and `mise run test:cargo` run the native key-policy test
before preparing their test shells with zero soft and hard core-dump limits. This
preparation applies to those child shells, not the caller's shell. For standalone
workspace tests, use the same explicit host preparation:

```sh
(
  set -e
  mbx test --locked -p sparkles-backup --features encryption --lib seal::memory::macos_tests::keys_require_explicit_process_preparation -- --exact
  ulimit -c 0
  mbx nextest run --workspace --no-fail-fast
  mbx test --workspace --doc
)
```

The Rust tests run under cargo-nextest, which runs test binaries in parallel and lists
every failure at the end. A test that runs past ten minutes is stopped and counted as a
failure. `.config/nextest.toml` holds these settings. Debug builds keep line tables only,
so backtraces have file and line numbers but a debugger cannot show variables. Set
`CARGO_PROFILE_DEV_DEBUG=true` for full debug information.

The default development and inherited test profile uses optimization level 0 so
`sparkles-openapi`, `sparkles-lsp`, `sparkles-runtime`, `sparkles-http`, `sparkles-mcp`,
`sparkles-assist`, `sparkles-server`, `sparkles`, `sparkles-backup` and the other
non-engine crates compile their libraries and test harnesses without optimization
overhead. Eleven compute-heavy engine and formatter crates (`sparkles-core`, `sparkles-owl`,
`sparkles-reasoner`, `sparkles-shacl`, `sparkles-shex`, `sparkles-incremental`,
`sparkles-graph`, `sparkles-text`, `sparkles-geometry`, `sparkles-ontology` and
`sparkles-fmt`) override `profile.dev` to optimization level 1 across all of their targets,
including their test harnesses. That optimization reduces execution time in compute-heavy
OWL, SPARQL, SHACL, ShEx, reasoner and formatter suites, while Boxington's cache reuses
their compiled library artifacts across builds. Line tables, debug assertions and overflow
checks remain enabled, and nextest enforces a ten-minute per-test timeout.
[Item 190](ROADMAP-DETAILS.md#tier-5-backlog) tracks the remaining reasoning development-build and runtime costs.

For debugging an engine crate with unoptimized code and full variable information while
non-workspace dependencies remain at optimization level 2 without debug info, override
that package's optimization level on the command line:

```sh
CARGO_PROFILE_DEV_DEBUG=true mbx test -p sparkles-reasoner --config 'profile.dev.package.sparkles-reasoner.opt-level=0'
```

The server stack is split across `sparkles-runtime` (the core runtime state,
authentication, replication, backup, settings and observability), `sparkles-http`
(the HTTP router, middleware, SPARQL/GSP/Fuseki handlers and domain routes),
`sparkles-mcp` (MCP protocol, tool adapters, wire schemas and memory CLI),
`sparkles-assist` (document ingestion, GraphRAG, Ask and Explain), `sparkles-openapi`,
`sparkles-lsp`, and `sparkles-server` (the CLI, embedded web UI and the thin `sparkles`
executable at `src/main.rs` with `test = false`). Locally, `mise run test` runs
`mbx test --workspace --no-run --lib` before invoking nextest so ordinary upstream
libraries and library `cfg(test)` unit-test harnesses build ahead of integration tests and
binary targets. In CI, the `Build tests` archive job invokes
`mbx nextest archive --locked --workspace` directly without that `--lib` pre-pass so Cargo
can overlap small integration-test compiles with the long `sparkles-core` unit-test tail;
the archive job's memory sampler (`scripts/ci-memory.sh`) records runner RSS across the
split graph (and the optional Linux arm64 and macOS CI jobs likewise invoke nextest
directly).

No single test should dominate a run, since nextest ends only when its slowest test does.
A test that loops over independent configurations, such as the crash images of each
commit mode in `power_loss.rs` or the cursor batch sizes in `w3c.rs`, is therefore split
into one test per configuration with the same assertions, so that the configurations run
in parallel. `.config/nextest.toml` starts the slowest tests first.

### Checks of a change

`mise run ci --changed <base>` and `scripts/ci.sh --fast --changed <base>` narrow the
`lint` and `test` tasks to the
workspace packages that the change since the merge base of `<base>` and `HEAD` can
affect. `scripts/changed-crates.py` maps each changed, uncommitted or untracked file to
the packages that read it. A file in a package's directory belongs to that package, and a
few files outside the crates, such as `docs/openapi.json` and `ui/`, belong to the
packages whose builds or tests read them. The selection then grows by every package that
depends on a chosen one through normal, build or dev-dependencies. Documentation and
scripts select no package. A change to a shared root, such as `Cargo.toml`, `.config/`,
`testsuite/` or `rust-toolchain.toml`, or to a file that the rules do not cover, keeps
the whole workspace. A change to `crates/sparkles-core` selects it and the packages that
depend on it, which leaves out about a tenth of the test time.

`Cargo.lock` and `mise.toml` are compared at the merge base and at the change. A lock
change selects the workspace packages whose locked dependencies, normal, build or dev,
reach an entry that it adds, removes or alters. A `mise.toml` change selects no package
when it alters only the definitions of tasks that the `lint` and `test` tasks do not
name, directly or through the tasks they name. Any other `mise.toml` change, and a lock
that does not parse or names a package it does not list, keeps the whole workspace.

Clippy runs with `-p` for each chosen package. nextest still builds the whole workspace,
so its test binaries are the ones a full run builds and the shared cache already holds,
and a `package()` filter runs only the chosen packages' tests. The doctests run for the
chosen packages that have a library. The batch gate uses the same
selection for the packages of a batch, as [Batch gate](#batch-gate) describes.

For a shorter local cycle, `mise run dev:check:changed [base]` uses the same selection
and passes the packages to both compilation and nextest. The base defaults to
`origin/main`. It checks all targets, builds library tests, runs nextest and runs the
selected doctests. An empty selection skips those commands. Package selection can
change the Cargo features that dependencies share, so the gate still checks the
workspace configuration.

`mise run dev:check:server-lean` and `mise run dev:check:http-lean` enable only
`auth` on the selected crate. These local checks leave the UI alone. The server
embeds an existing UI build or uses its built-in placeholder.

Run these checks on available local implementation and build hosts first. Use
Boat for overflow, isolation or additional parallel capacity, after checking the actual
worker's tools and resources. Keep designated benchmark workers free of builds and gates
unless the host policy explicitly permits an idle fallback. The
[remote executor guidance](#remote-executors) applies to both implementation and validation.

`scripts/remote-ci.sh --host <host> --base origin/main HEAD` runs these checks on a gate
host or an admitted Boat worker and brings the logs back to `.artifacts/remote-ci`.
`scripts/remote-ci.sh --host <host> --premerge <rev>` runs `scripts/premerge.sh` there in
the same way. Each job is one systemd user unit on the host that holds the host's heavy
lock, so jobs from several lanes queue rather than compete. `--no-wait` starts a job and
returns, and `--status` and `--fetch` follow it later. The
[remote CI section](REMOTE-EXECUTORS.md#remote-ci) describes the bounds on a Boat worker.

`mise run check:remote --host <host> '<command>'` runs one targeted step the same way, such
as `mbx check`, `mbx clippy --all-targets -- -D warnings` or `mbx nextest run -p <crate>
--test <name>`, and prints the command's log and exits with its code. It checks the
working tree as it is, with its uncommitted and untracked files, unless `--commit` asks for
`HEAD`. The tree travels as a temporary commit object whose parent is `HEAD`, which a
private index writes, so the branch, the index and the stash are left alone. The host
checks out the whole commit, `rust-toolchain.toml` and `mise.toml` included, exports
`RUSTUP_TOOLCHAIN` from `rust-toolchain.toml` and runs the command under `mise exec`, so the
pinned compiler and the pinned mbx apply. The log starts with the `rustc --version` and
`mbx --version` the command used. The step is a job of `scripts/remote-ci.sh --cmd`, so it
waits for the host's heavy lock and needs the host's disk floor, as lane CI does.

A job of `scripts/remote-ci.sh` exits with the code of its check, and with codes of its own
when the check did not finish. Exit 2 means the job could not be set up and exit 3 that too
little time was left before its end. Exit 4 means the host refused the job at admission,
most often because its disk was below its floor, and exit 5 that the disk fell under
`REMOTE_CI_RUN_FLOOR_GIB` during the run. A refusal for the disk writes `disk-below-floor`
to the job's `outcome` file, and `remote-ci.sh` then says that the result says nothing about
the commit. Any other refusal names its reason in the job's `progress.log`. Exit 6 means the check was stopped and its
processes could not be shown gone, so the worktree stays on the host for a later cleanup. A
command that itself exits with one of these codes is told apart by the `outcome` file and
the job's `progress.log`. The [remote CI section](REMOTE-EXECUTORS.md#remote-ci) gives the
details.

### Script tests

The Python tests for CI, gate and benchmark scripts live in `scripts/bench-tests`.
`mise run test:bench-scripts` runs them in up to eight worker processes via
`scripts/unittest-parallel.py`, matching serial `python3 -m unittest discover -s
scripts/bench-tests` when tests do not share cross-process state. The runner discovers the
suite once, spawns one process per module or package, re-discovers to verify identical test
ordering, and runs each slice as discovered so import errors, skips and module/class
fixtures behave identically. The three long tests in `test_x08_latency` split one per
process (a `--split` module is split only when it has no fixtures, imported classes or
repeated tests).

The runner falls back to a single serial process (reporting why) when a module defines
`load_tests`, contains custom suites outside default `TestCase` suites, rebinds unittest
suite classes, or runs one module's test classes under another module. A suite that
replaces both `run` and `countTestCases` while hiding `_tests` fails with exit 1. Because
shared module globals or repeated-import side effects cannot be detected automatically,
the [nightly gate](#nightly-gate) runs the suite both ways and fails if verdicts or counts
differ.

* **Verdicts and leak checks.** Each process writes a result record, and the runner
  decides from those records rather than printed text (an incomplete record fails; zero
  run and zero skipped exits 5). `test_zz_process_leaks.py` runs last over all processes'
  unwaited subprocess reports.
* **Deadlines and cleanup.** Default timeouts are 300 s for discovery (`--discover-timeout`),
  900 s per worker (`--unit-timeout`) and 2,400 s for a serial fallback (`--suite-timeout`).
  On timeout or SIGINT/SIGTERM/SIGHUP, active process groups and descendants receive
  SIGTERM followed by SIGKILL after `--grace`. `--keep DIR` retains discovery, plan, logs
  and records, and interpreter `-W` flags propagate (so `python3 -Werror` matches serial
  `unittest`).
* **Platform and shadowing fallbacks.** Parallel isolation uses Linux `/proc` and `prctl`;
  non-Linux hosts, or discovery/working directories containing files shadowing pre-loaded
  stdlib modules (such as `json.py` or `locale.py`), hand off to serial `unittest discover`.
* **Direct runs.** `test_main_guard.py` runs `scripts/check-main-guard.py`, which fails when
  a tracked Python file has a statement after its `if __name__ == "__main__":` block. A
  direct run would exit in the block and skip the test classes below it.

Every test module in `scripts/bench-tests` must import `git_isolation` first
(`test_git_isolation.py` enforces this), stripping host `GIT_*` variables and global Git
config so fixture repositories see only their own settings.

### Remote executors

Prefer available local resources before renting another worker. A 16 GiB Boat worker is
the normal starting point for overflow builds and tests. Check aggregate memory, swap,
disk and competing work before admitting a heavy job, and cap it where systemd is
available. Boxington schedules builds but does not isolate other memory consumers.
Start with one heavy job per worker, and use measurements to justify more concurrency or
a larger machine. Namespace is not used, and a workflow that only Namespace supported
waits for a Boat or local equivalent.

Keep ordinary implementation and test iterations on a warm worker within its assigned
lifetime. Record its explicit sandbox ID, environment version, source and branch,
resource deadline and snapshot identity when applicable.

Use named controllers or native units for long commands, and retain command logs and
exit results alongside the source and configuration used. Observe an uncertain launch by
its existing IDs before submitting another one. Copy selected source and result files,
and forward private application ports when needed. Before stopping, snapshotting or
deleting a worker, retain evidence, close its owned processes and release Boxington
leases. A resumed worker needs fresh source, tool and resource checks before work
continues. Update its recorded deadline and cleanup guard when extending its lifetime.
Reuse workers and prepared snapshots to reduce setup work and sandbox starts, within
the account's shared daily and rate limits.

Development environments and CI runners have separate setup and authentication. Inject
development credentials into owned development sandboxes. The CI workflows build with
GitHub's own caches and hold no cache credentials. Reusable dev and CI seeds are separate
and contain no credentials or live leases.
Verify snapshot and credential behavior before treating a seed as reusable. Tool setup
alone does not qualify a compiler workload or snapshot lifecycle.

The provider-neutral `bench:remote`, `bench:remote-writes` and `bench:jena-remote`
commands accept an explicit admitted `boat:bx_ID` worker, as do build hosts, partitioned
test shares and gate hosts. [REMOTE-EXECUTORS.md](REMOTE-EXECUTORS.md) covers
qualification, job environments, warm reuse, artifact transport and cleanup. The batch
query screen runs on a quiet Intel host (`atlas` or `forge`) as the screen of record,
while `mise run bench:remote --executor boat:bx_ID --build-host boat:bx_ID origin/main HEAD`
provides an approximate quick screen on an admitted Boat worker, as
[BENCHMARKING.md](BENCHMARKING.md) describes. The
retired `bench:nsc` tasks are unsupported. Changing placement preserves tests, benchmark
comparability and acceptance criteria.

### Known flaky tests

nextest retries a test only when `.config/nextest.toml` lists it by name as flaky, and
each listed test has a roadmap item to make it deterministic. A retry prints a `TRY` line
when it happens, and the final summary lists the test as `FLAKY`. `mise run test` writes
the tests that passed only on a retry to `.artifacts/ci/flaky-tests.txt`, and
`scripts/ci.sh` repeats them at the end of its summary. A test that fails every attempt
still fails the run. The batch gate adds one rerun of each failed test, alone, as
[Reruns of failed tests](#reruns-of-failed-tests) describes, and `mise run test` itself
retries no other test.

Test harnesses that start `sparkles serve` use `--port 0` to let the kernel assign a
loopback port when the child binds. They read the address from that child's startup log
before making any HTTP requests. A harness that allows a fixed port still waits for its
own child's bind record. Tests that need an open dataset wait for readiness or retry
the query. The kernel assigns and binds the port in one operation, and can reuse the
address once the child closes its listener.

### Partitioned test runs

`mise run test:partitioned` builds every test binary once with `mbx nextest archive`,
runs one share of the tests on this machine and sends the archive to the other machines,
where nextest runs the other shares with `--partition slice:K/N`. The machines come from
`--hosts`, `TEST_PARTITION_HOSTS` or a `TEST_PARTITION_HOSTS=` line in
`~/.config/sparkles/test-partition.env`. An entry is an ssh host or `boat:bx_ID` for an
admitted warm worker. The `nsc` and `nsc:MACHINE` selectors are retired and unsupported.
An ssh host that is busy is left out, which means that another process holds its
`~/lanes/.heavy.lock`, a gate unit runs there, its load exceeds half its processors or it
has less than `TEST_PARTITION_MIN_FREE_GB` (default 40) GiB free. `--transport hc` starts
each ssh host's share as a named terminal of the maintainer's terminal service, and the
default starts it detached over plain ssh. Either way the share survives a dropped
connection.

A Boat share checks its admission and remaining lifetime, uses the qualified installed
tools and retains the existing archive and coverage checks. It never installs or
refreshes toolchain pins during a job ([ROADMAP.md](ROADMAP.md), item 762).

The test binaries hold the absolute paths of the checkout that built them, from
`CARGO_MANIFEST_DIR`, `CARGO_BIN_EXE_*` and `CARGO_TARGET_TMPDIR`. Each share therefore
runs at the same absolute path as the building checkout. The run creates that directory
on each machine, marks it as a share directory and refuses a machine where the path exists
without the mark. It copies the tracked files, `ui/build` and the conformance suite
directories the local tests read, and it extracts the archive there as it arrives. A
binary whose loader the machine lacks, such as one built against a Nix
store, gets the machine's own loader.
Each share's JUnit report, log and exit code land in
`.artifacts/test-partitioned/<time>/share-K/`, and the run fails unless every share passed
and the shares together ran exactly the tests that an unpartitioned run selects.
A run that ends, times out or is interrupted stops each remote share's process group,
with KILL after 30 seconds, and removes the share's directory and lock only once the group
is gone. When the group survives, the directory and its lock stay and the run names them.
Arguments after `--` are nextest filters for both the listing and the shares, and
`--reuse DIR` sends an earlier run's archive again without a build. Doctests do not
archive, so `mise run test` still runs them.

### Conformance suites

`crates/sparkles-core/tests/w3c.rs` runs the W3C SPARQL suites vendored in an Apache
Jena checkout. It looks for the checkout at `../../apache/jena`, next to this
repository, or at `SPARKLES_W3C_DIR`. The SHACL suites come from the same checkout, or from
`SPARKLES_SHACL_TESTS`. Without the checkout, the suites are skipped.
`scripts/fetch-test-suites.sh DIR` fetches every suite the tests read, at the commits CI
pins, as shallow sparse checkouts of about 50 MB, and prints the variables that point the
tests at them (`export $(scripts/fetch-test-suites.sh .artifacts/test-suites)`).
`mise run test:w3c` runs each suite and each cursor batch size as its own test, and the
tests run in parallel, since each keeps its own state and prints its summary as one line.
On a 20-core gate host that took the suite from 433 to 82 seconds, and the plain spill
matrix from 156 to 66.

All of these suites pass: 482/482, 328/328, 157/157 and 269/269 for SPARQL, and 98/98
and 20/20 for SHACL. The eight SHACL 1.2 list tests pass, and all 32 test pairs of the
SHACLC suite read to the expected graph and write back to it.
`crates/sparkles-core/tests/w3c-known-failures.txt` lists known failures and is empty.

The `reference_` tests of `w3c.rs` answer the query evaluation tests with the test-only
reference evaluator in `crates/sparkles-core/tests/support/reference`, which follows the
SPARQL algebra literally and shares only the parser with the engine. They compare
literals by their exact form, numbers by value and ORDER BY results in order, and
`crates/sparkles-core/tests/w3c-reference-known.txt` lists the tests it answers
otherwise, which is none. The seeded queries of `tests/query_cursor.rs` take the
evaluator as their oracle, and the optimizer, index-join and string-filter tests of
`src/sparql` compare the engine with it as well as with `Optimizations::NONE`. Both go
through `check.rs` beside the evaluator, which passes no answer that the specification
forbids and reports a partial, unordered or skipped comparison where it cannot decide. A column of open values,
such as a SAMPLE or a RAND, is compared only by its place in the rows. A number in a column
that only computed values bind is compared by datatype and value, and every other term
exactly. An ordered or sliced answer must be a slice of an order that ORDER BY allows,
with the sort keys that the evaluator reports. An answer whose rows an open value decides
is not compared. The evaluator follows Jena where Jena's reading differs from the
specification's text and the engine follows Jena, and `with_spec_readings(true)` selects
the text, which the W3C suites take. `SPARKLES_REFERENCE_KEEP_GOING=1` makes the seeded
queries report every disagreement before they fail, and `SPARKLES_REFERENCE_SKIPS=1` makes
the seeded queries count their partial, unordered and skipped answers by reason and the
other tests print each query they do not compare with the evaluator.

`mise run test:jsonld` fetches the W3C `json-ld-api` and `json-ld-framing` suites and runs
their expansion, compaction, flattening, RDF conversion and framing manifests, with positive
and negative tests, against `sparkles_io::jsonld`. Remote contexts are answered from the
checkout, so the tests make no network request. Tests of the JSON-LD 1.0 processing mode and
specification are skipped, since only 1.1 is implemented. Framing tests that ask for the 1.0
mode run with its two different defaults, except those that use the `@last` embed flag. The remote document and HTML manifests
are not run, because they test HTTP content negotiation and script extraction, which the
module does not provide. Each run prints the number of tests passed, failed and skipped.
`crates/sparkles-io/tests/jsonld-known-failures.txt` lists known failures, and a listed test
that passes is reported. A run that sets `SPARKLES_JSONLD_SUITES`, as the task does, fails when
a manifest is missing. The task also stops when the suites cannot be fetched. The batch gate does not run this suite.

The shexTest suite comes from the same Jena checkout (`jena-shex`). Set
`SPARKLES_SHEX_TESTS` to use an upstream shexTest checkout instead.
`crates/sparkles-shex/tests/known-failures.txt` lists the tests that fail, with reasons.
Sparkles passes all 425 syntax, 99 negative-syntax, 14 negative-structure and 418
representation tests, and reads and writes all 418 ShExR schemas. Of the validation
tests, 1,062 pass and one is a known failure. The 42 tests that check blank-node labels
are skipped, because the store does not keep them.

The OWL 2 test cases of the W3C OWL Working Group come from their approved export,
`all.rdf`, which `scripts/fetch-test-suites.sh` downloads at a pinned checksum and
`SPARKLES_OWL2_TESTS` names. `mise run test:owl` reads each of the 335 cases with an
RDF/XML ontology. A case the suite places in OWL 2 DL must read strictly and pass the DL
check, and a case outside OWL 2 DL must fail it. The EL, QL and RL checks must agree with
the profiles each case lists, and every ontology in OWL 2 DL must round-trip through
the forward and reverse mappings. `crates/sparkles-owl/tests/w3c_owl_known.txt` lists 31
known differences with their reasons. Most are cases that type their entities in the
OWL 1 way or use anonymous individuals in a profile whose grammar has none.

`mise run test:tck` runs the read scenarios of the openCypher TCK from a checkout that
`scripts/fetch-test-suites.sh` fetches and `SPARKLES_TCK_DIR` names. The harness builds each
scenario's graph as RDF, runs the query through `sparkles-cypher` and compares the rows or
the error. An expected error must have the type that the scenario names and occur in the
phase that it names, compile time or run time.
`crates/sparkles-cypher/tests/tck-exclusions.txt` lists the scenarios that
Sparkles does not pass, each with a reason that `tests/tck.rs` knows. A reason excuses only
the kind of failure that it explains, so a panic, an engine error or a gap in the harness
fails the run even for an excluded scenario. An excluded scenario that passes also fails
the run, which keeps the list exact. The task fails when the fetch fails or the checkout
holds fewer scenarios than the pinned commit. `SPARKLES_TCK_SUGGEST=1` prints an entry for
each scenario that fails and is not listed.

`mise run test:bolt` runs the official Neo4j drivers at pinned versions against two debug
servers, one with TLS, over the `bolt` and `neo4j` address schemes. The versions cover Bolt 5.4,
5.6 and 5.8. `scripts/bolt-drivers/run.py` downloads the drivers into `.artifacts/bolt-drivers`
and needs Python, Node.js, Go and a Java development kit. Naming drivers, as in
`mise run test:bolt python go`, runs only those. The drivers run as separate programs, and nothing
of them is copied into the repository. `mise run bolt:fuzz` fuzzes the codec and the state
machine.

`mbx test -p sparkles-reasoner --test w3c_owl2_rl` runs the 70 approved cases that list
the OWL 2 RL profile against the `owl-rl` profile. It reads `SPARKLES_OWL2_TESTS`, or the
file that `scripts/fetch-test-suites.sh` writes by default, and is skipped when neither
exists. Each consistency, inconsistency, positive entailment and negative entailment test
of a case is one verdict, and each verdict runs with the default closure operators and
with every rule evaluated as written. The [test roster](../crates/sparkles-reasoner/tests/w3c_owl2_rl.rs)
expects 97 of 102 verdicts to pass in each mode. Four conclusions contain no
checkable axiom. The remaining case expects a reflexive property inference
outside OWL 2 RL. A change to a known outcome fails the test.
An error of the test, such as a diagnostic check that does
not finish, fails it whether or not the verdict is listed, and the test pins the number
of verdicts of each kind in both modes.

### Fast parser comparison

`mbx test -p sparkles-io --test fast_parsers_proptest` gives random documents to the fast
parsers and to the reference parsers, and fails when they disagree. The documents are
N-Triples, N-Quads, Turtle, TriG and SPARQL results in JSON, TSV and XML, and some hold a
small defect. The RDF parsers also run on several threads with small chunks, so that a piece
can start in any part of a document. The test counts the documents that strict mode reads in
more than one piece and fails when they are too few to say much about the parallel readers.
SPARQL results in RDF Thrift have no reference parser and are written and read back.
`PROPTEST_CASES` scales the number of documents from its default of 256, so
`PROPTEST_CASES=25600` runs a hundred times as many. The test allows a known difference from
`sparesults` only where the document itself shows it, through an independent check or a
repaired document on which both sides agree.

### Feature builds and cited paths

`mise run lint:features` (`scripts/lint-features.sh`) runs clippy, with warnings as
errors, over the builds that `mise run lint` does not cover:

* the server with no optional feature, with each default feature but `mimalloc` on its
  own, with `geo-epsg`, and with `mcp,shacl`, `mcp,shex`, `mcp,fmt` and `graphql,shacl`;
* `sparkles-core`, `sparkles` and `sparkles-fmt` with their features off;
* `sparkles-client` without its blocking facade;
* the `sparkles-backup` library without a backend.

Code that only some features use is gated on those features, and this task catches dead
code and missing gates. Every combination shares the workspace target directory. The
first run builds the dependencies once per feature set. After that, a change costs a
minute or two.

`mise run test:features` (`scripts/test-features.sh`) runs the server's unit and
integration tests with default features off and one optional feature set enabled (`none`,
`auth`, `reasoning,auth`, `mcp`, `memory`, `graphql` and `shacl`). Because ordinary runs
test only default features, feature-specific route or command tests need
`#[cfg(feature = "...")]` gates (on the test or whole file).

The script runs every set even after one fails, writes each log to
`.artifacts/test-features/<set>.log` and exits non-zero if any fails. Command-line
arguments select subsets (for example `scripts/test-features.sh none mcp,shacl`). Sets
share the workspace target directory so dependencies compile once, and `CARGO_BUILD_JOBS`
caps compile concurrency. Because each set recompiles `sparkles-server` (1–2 minutes warm,
longer cold), `mise run ci` runs this task only when requested with
`--exhaustive-features` or by task name, and `mise run ci:fast` omits it.

Without the `ontology` feature, the ontology HTTP routes remain registered and answer
`501` after the usual request authorization. The `reasoning,auth` test set exercises
reasoning and authorization with ontology and MCP disabled, including cached reasoning
and stored-answer visibility.

`mise run lint:doc-paths` runs `scripts/check-doc-paths.py --code` (verifying every
`crates/sparkles…` path cited in the README, `docs/**/*.md`, crate READMEs and Rust source
comments, expanding `{a,b}` groups and skipping planned paths in its `PLANNED` set),
`scripts/check-doc-links.py` (verifying local links, anchors and images on the public
documentation entry pages) and `scripts/check-doc-style.py` (checking the pages in its
`CONFORMING` list against the [style guide](contributing/style-guide.md)). Run
`python3 scripts/check-doc-style.py --changed` to check the lines a branch adds or edits on
any other public page.

### PKCS#11 client tests

The Unix fixture creates a temporary SoftHSM token. It needs `softhsm2-util`,
OpenSC's `pkcs11-tool` and OpenSSL on the search path. Set `SPARKLES_TEST_SOFTHSM`
to the absolute path of SoftHSM's module and run
`mbx test -p sparkles-tls --all-features --test pkcs11 -- --nocapture`.
Setting `SPARKLES_BIN` to the absolute path of a built CLI adds a loopback
`sparkles ping` with mandatory client authentication. CI requires both checks.

### Jena client tests

`mise run test:jena-clients` (`scripts/test-jena-clients.sh`) builds a debug server, starts
it with a temporary data directory, a kernel-assigned loopback port and
`--gsp-direct-naming`, and runs
`testsuite/jena-clients/JenaClients.java` with Java's single-file launcher. The program
uses Jena's `RDFConnectionRemote`, `RDFConnectionFuseki`, `GSP`, `DSP`, `QueryExecHTTP`
and `UpdateExecHTTP` with every query send mode, result format and RDF syntax Jena has,
gzip in both directions, uploads, direct naming and SHACL. It sends patches written by
Jena's text and binary patch writers to the patch endpoint and compares the result with
Jena's own application of them. It also makes the admin calls
Fuseki's clients make, such as creating datasets from forms and assemblers, backups,
compaction, tasks, statistics, offline datasets and the validators. It prints a line per
check and exits with the number of failures. Jena and a JDK come from nixpkgs unless
`JENA_HOME` and `JAVA` name them, `SPARKLES_BIN` picks another server binary, and `PORT`
another port. The task is not part of `mise run ci`.

The JVM binding's tests compile the same file. `JenaClientsTest` runs its SPARQL and Graph
Store protocol checks against Jena's Fuseki, first over Jena's in-memory dataset and then
over a `sparkles:DatasetSparkles` that Fuseki's assembler opens, and fails when Sparkles
does not pass a check that Jena passes. It also runs the connection checks on an embedded
`RDFConnection.connect(dataset)` over both. These run with `mise run jvm:test`, so the
file keeps to Java 17 and to Jena's own classes.

### Browser integration tests

`mise run ui:e2e` builds the formatter's WebAssembly module, the UI with the module and a
debug server. It starts two `sparkles serve` processes on kernel-assigned loopback
ports, each with a temporary data directory. The first has a small dataset and an auth configuration
with users and API tokens. The second runs without auth and allows private outbound
addresses. The task then runs the Playwright tests in `ui/tests/e2e` in headless Chromium
and stops the servers. The Pattern pane, the plan's pattern and **Apply to query** in the
facets of a query have no server fallback, so their tests need the module. Before the
servers start, the setup looks for the module in the directory that `SPARKLES_UI_DIR`
names. Without that setting it looks in `ui/build` when the binary is the default debug
build, and it skips the check for another binary, whose UI it cannot see. It stops with a
message when the module is missing. `SPARKLES_E2E_NO_WASM=1` skips the check, and the
tests that need the module still fail without it.

To test another binary, set `SPARKLES_BIN=path/to/sparkles`. Extra arguments go to
`playwright test`, as in `mise run ui:e2e -- -g Similar`. The flake's dev shell provides
a Chromium that matches the pinned `@playwright/test`, so run the task as
`nix develop -c mise run ui:e2e`. Elsewhere, the task downloads Chromium with
`playwright install chromium`. The task is not part of `mise run ci`. On Linux, the
flake runs the same tests as its `ui-e2e` check (see [Nix](#nix)).

`mise run ui:e2e:mock` runs the Playwright tests in `ui/tests/mock` against the mock
server in `ui/mock`, which covers pages and states that a real server reaches only with
effort. The mock keeps its state across tests, so the suite runs in one worker and takes
about eleven minutes. A test that needs a dataset in a known state makes its own, because
other tests write to the seeded `foaf` dataset and a backup restore replaces its history.
The Pattern pane, the visual query builder and the facets of a query have no server
fallback and need the formatter's WebAssembly module. The task builds it with `ui:wasm`
first, and a direct `pnpm e2e:mock` stops with a message when the module is missing. The
task is not part of `mise run ci`.

### Crash tests

`scripts/power-loss.sh` runs the crash tests of
[X09](specs/X09-group-commit-by-default.md) sections 10.2 and 10.4 with a release build
and `scripts/crash-harness.rs` (compiled as a single file with `rustc --edition 2024 -O`).
Neither `logwrites` nor `kill9` runs in `mise run ci`, while the harness's own unit tests
run in `test:bench-scripts`.

* `logwrites` (requires root and device-mapper `log-writes`) records every write, flush
  and FUA under a 16-writer load and replays crash images (1,000 by default), verifying
  each recovered store. Failures retain the log and first three failing images, and
  `crash-harness replay --only` reproduces any other failing image from the same seed.
* `kill9` kills the server at random points under the same load (200 times by default)
  and verifies every receipt after restart; passing a directory instead of `ext4` or `xfs`
  needs no root.
* `selftest` (no root) verifies that the driver rejects 507 write refusals, passes a
  working load and fails unmarked logs; run it after changing the harness.

A load with zero receipts, failed writes or failed `logwrites` marks fails the run.
`--index text`, `geo` or `embed` enables the corresponding index before the load and
checks index agreement after recovery. Both `--fs` and `--work` must exist:

```sh
mkdir -p /tmp/plt
scripts/power-loss.sh selftest --fs /tmp/plt --sparkles target/release/sparkles \
  --harness ./crash-harness --work /tmp/plt
```

### Spill acceptance tests

For the [X08](specs/X08-disk-spill-and-server-memory.md) spill conformance matrix, run `SPARKLES_W3C_SPILL=plain mise run --force test:w3c`
and repeat with `SPARKLES_W3C_SPILL=encrypted`. Cursor query passes then use a 1 MiB
memory budget and a private spill directory per query at batch sizes 1, 2, 3 and 4,096.
Eager passes retain their ordinary options. These runs enable spill for the conformance
fixtures, and the dedicated spill tests force physical spill on their own.

The X08 acceptance criteria A11 and A12 use the `spill_acceptance` example. It produces
20 million mixed-type sort rows or 10 million groups from compact streaming fixtures,
checks an unlimited eager reference and independent result oracles, and requires
physical spill within the configured budget. The `all` case runs all eight aggregate
functions together, and separate cases also check each function. These tests need a
lot of memory, so they run outside ordinary CI, on a host with its own build target.

```sh
set -eu
for mode in plain encrypted; do
  RAYON_NUM_THREADS=2 mbx run --release -p sparkles-core --example spill_acceptance --features text,geo-epsg,zstd,brotli -- sort "target/x08-acceptance-$mode/sort" 10000 2000 "$mode" 64
  for case in all count sum avg min max sample concat count-distinct distinct; do
    RAYON_NUM_THREADS=2 mbx run --release -p sparkles-core --example spill_acceptance --features text,geo-epsg,zstd,brotli -- "$case" "target/x08-acceptance-$mode/$case" 10000 1000 "$mode" 64
  done
done
```

Each invocation requires a fresh output directory and saves its query, actual plans,
counts, budget, spill writes and cleanup checks. Smaller dimensions exercise the same
oracles but do not count as full-scale acceptance. Keep the source revision, toolchain,
features and process memory beside the results, and make sure the host has the memory
free before starting the full matrix.

## Language bindings

### Python bindings

`crates/sparkles-py` builds the `sparkles` Python package
([USAGE](USAGE.md#python), [spec P01](specs/P01-python-bindings.md)). The crate is its
own cargo workspace, excluded from the root one, so `mbx build`, `mise run lint` and
`mise run test` neither compile PyO3 nor need Python. It has its own `Cargo.lock`. When
the library crates gain a dependency, `py:test`, `py:lint` and `mise run licenses` add it
to that lock, as cargo does with the root lock, and the changed file is committed with
the rest. `mise run py:lock` refreshes the lock from the root one, so that both resolve
the same versions. `py:build`, `licenses:check` and the flake's check use the lock as it
is and fail while it lacks something the crate needs.

`mise run py:test` (`scripts/py-test.sh`) builds the extension with cargo in the root
`target` directory, so it reuses the workspace's compiled dependencies. It assembles the
package in `target/py` and runs `crates/sparkles-py/tests` with pytest. The tests include
mypy's `stubtest`, which checks the `.pyi` stubs against the compiled module, and rdflib
interoperability tests. `crates/sparkles-py/tests/requirements-test.txt` pins pytest, mypy
and rdflib, and the wheel workflow's `scripts/py-wheel-test.sh` installs the same versions,
so both run the same stubtest. The script uses the `python3` on PATH when it has those
versions, and otherwise installs them into a virtual environment in `target/py-venv`.
Both scripts set `SPARKLES_PY_TEST_DEPS=required`, which makes a missing mypy or rdflib
fail the run. Without that variable, as under a bare `pytest`, those tests skip. Extra
arguments go to pytest, as in `mise run py:test -- -k transaction`.

`test_rdflib_conformance.py` runs rdflib's own store, graph, dataset and SPARQL tests with
Sparkles as rdflib's default store. The unmodified upstream files are in
`crates/sparkles-py/tests/rdflib_upstream`, whose
[README](../crates/sparkles-py/tests/rdflib_upstream/README.md) says what they cover and how
to update them. `exclusions.py` there names each test that differs, with its reason, and an
excluded test that starts to pass fails the run.

`py:test` then runs the stub test again on the oldest Python that the package supports,
which it reads from `requires-python` in `crates/sparkles-py/pyproject.toml`, since the
stubs can differ there. The extension is built for the stable ABI, so the same build loads
on that interpreter. `uv` makes the interpreter's virtual environment in
`target/py-venv-<version>` with the same pinned dependencies, and only `test_stubtest`
runs in it, which adds a few seconds. The extra arguments do not reach this run. When
the interpreter on PATH is already the oldest one, it runs the stub test a second time with
that interpreter and needs no `uv`. Without
`uv` a plain run prints a warning and goes on. The batch gate sets
`SPARKLES_PY_OLDEST=required`, and there a missing `uv` fails the run. `mise run py:lint` runs clippy on the crate with its
default features and with none. Both tasks are part of `mise run ci`. The first run
compiles the crate and the engine for the Python build, and later runs take seconds.

`mise run py:sdist` writes the source distribution to `target/wheels` with
`scripts/py-sdist.py`. `maturin sdist` copies the crate and its path dependencies but not
the vendored crates that the crate's `[patch.crates-io]` names, so the script adds them
to the archive and points the patches at them. `mise run py:wheel-test -- <wheel or sdist>
<python>...` installs a package into a fresh virtual environment for each interpreter
and runs the pytest suite against the installation (`scripts/py-wheel-test.sh`).

#### Release workflow

`.github/workflows/python-wheels.yml` runs on pushes to `main` and pull requests that
touch the bindings or a crate they build on, on `v*` and `py-v*` tags and by hand. Tags and manual
runs build abi3 wheels with maturin-action for manylinux 2.28 and musllinux 1.2 on x86_64
and aarch64, macOS and Windows on both architectures, and a source distribution. Pushes and pull
requests build only the x86_64 manylinux wheel, in the dev profile. The arm64 wheels build
on arm64 runners, so their tests run natively. Each job installs what it built with `py-wheel-test.sh` and
runs the tests on CPython 3.10 and 3.14 where the runner has both. The musllinux
wheels are tested in an Alpine container, and the sdist job builds a wheel from the
sdist before testing it. Every package is uploaded as an artifact.

The publish job sends the artifacts to PyPI. [Releases](#releases) describes how to
set it up and run it.

The x86_64 manylinux and musllinux builds can be reproduced locally with Docker in the
`quay.io/pypa/manylinux_2_28_x86_64` and `musllinux_1_2_x86_64` images, with
`maturin build --compatibility manylinux_2_28` or `musllinux_1_2`, and the musllinux
wheel can be built from the sdist. The macOS and aarch64 wheels are built only by the
workflow.
`actionlint` checks the workflow file.

### JVM bindings

`crates/sparkles-ffi` is the native library of the JVM bindings
([USAGE](USAGE.md#jvm-apache-jena), [spec P04](specs/P04-jvm-bindings/README.md)). It exports
the engine through UniFFI 0.32 and is its own cargo workspace with its own `Cargo.lock`,
for the same reasons as `crates/sparkles-py`. UniFFI's bindings generator, with its
template engine and object-file reader, is a binary of the crate behind the `bindgen`
feature, so the generated Kotlin and the library's scaffolding always come from the same
UniFFI version. `mise run jvm:lock` refreshes the lock from the root one.

The library also exports the C interface of `crates/sparkles-ffi/include/sparkles.h`, which
is written by hand in `crates/sparkles-ffi/src/c_api.rs`. `SPARKLES_C_ABI_VERSION` rises
with a change that breaks a compiled caller, such as a changed signature, a reused status
value or a changed meaning. A new function or status leaves it alone. The crate's tests
compare the header with the library's functions, statuses and version, and compile
`crates/sparkles-ffi/examples/gate.c` as strict C11 where `cc` is installed.

`mise run jvm:native` (`scripts/jvm-native.sh`) builds the library in release mode in the
root `target` directory and writes its generated Kotlin to `target/jvm/uniffi`.
`jvm:build`, `jvm:test` and `jvm:sample` run Gradle through `scripts/jvm-gradle.sh`, which
runs the same script first inside the target lease that Gradle then runs in. It holds a
checkout lock from that build until Gradle exits, so two JVM tasks at once do not
regenerate the bindings while the other's Gradle reads them. The Gradle build in `jvm/` runs through
its checked-in wrapper and reads both paths, which the Gradle properties
`sparkles.nativeLib` and `sparkles.bindings` can change. It compiles the generated code
on its own, puts the library into the jar under
`io/github/kclejeune/sparkles/native/<os>-<arch>/` with its SHA-256, and compiles the
library in explicit API mode with warnings as errors. `mise run jvm:test` runs Jena's
contract tests from Jena's published test jars, the acceptance examples of the spec, and
jena-core's JUnit 3 graph suite. `mise run jvm:sample` builds the Java sample with
`-Xlint:all -Werror` and runs it.

`JVM_PROFILE=dev` selects the development build, which reserves more stack per query
plan level. Gradle runs its tests with `-Xss4m` for Java threads and
`RUST_MIN_STACK=4194304` for Rust workers in this profile. These settings keep the
tests' query and update callbacks on the original thread stacks. HotSpot can refuse
a JNA callback on a stack segment that the engine allocates for a deeper plan.

The library also exports hand-written JNI entry points for the reads that small requests
make most often (`crates/sparkles-ffi/src/jni_calls.rs`). The Kotlin side of them is
`SparklesJni` in `jvm/sparkles-jena/src/ffi/kotlin`. They are in the same library file,
which `SparklesJni` loads a second time with `System.load` so that the JVM binds them, and
they work on the objects UniFFI made. Their signatures name the transparent wrappers of
`crates/sparkles-ffi/src/jni_calls/typed.rs`, which hold every JNI call and refuse a zero
handle and one with UniFFI's mark of a foreign handle. The `ffiBindings` Gradle task adds
a helper that borrows an object's handle to every generated class, and it sends the frees
of read transactions, queries and cursors through JNI. The task fails the build when the
generated code does not have the shape it expects, as after a UniFFI upgrade. The system
property `sparkles.jni=false` keeps every call on UniFFI, and a list of `read`,
`contains`, `count`, `find`, `query` and `write` turns on only those groups. A pattern
and a write batch cross as the Kotlin writer's own array and its length, and a query's
later batches return their native time in the same call. A query's bindings resolve their
cells from the batch when they are read, so a binding that an application keeps holds its
whole batch and the term table of that time in memory. `mise run jvm:test` runs the
suite twice, as `test` with the JNI calls and as `testUniffi` without them, and
`mise run bench:bindings --jvm-opts=-Dsparkles.jni=false` measures the UniFFI calls alone.

`mise run bench:jena` compares realistic Jena work on Sparkles, TDB2 and Jena's in-memory
dataset at one and four threads. Its cases are Model and Graph calls, Jena's RDFS
reasoner, small SPARQL queries, parameterized queries, small updates and Model writes, a
bulk load and queries through Fuseki. Every arm runs in fresh JVMs in A/B/B/A order, the
answers are checked first, and the results go to `.artifacts/bench-jena/results` as
`summary.md` and `raw.json`. An arm is an engine with JVM options, so a system property
that turns a feature off gives a before arm. `mise run bench:jena-remote --executor
boat:bx_ID` runs the same comparison on an admitted Boat worker. It builds the bindings
here, ships them with a Temurin JDK and a standalone CPython, and downloads the results
to `.artifacts/screen-jena/<time>`.

`./gradlew :sparkles-jena:perfCheck -Pdata=DATA.nt -Pqueries=QUERIES.tsv`, run in `jvm/`,
times queries through Jena on Sparkles, through the native library alone and on an
in-memory TDB2 dataset. `mbx run --release --example perf --manifest-path
crates/sparkles-ffi/Cargo.toml --target-dir target -- DATA.nt QUERIES.tsv 10` times the same
queries through the Rust API. Each line of `QUERIES.tsv` is a name, a tab and a query.

The build assembles `sparkles-jena`, `sparkles-jena-natives` and a Fuseki bundle,
`sparkles-jena-all`. Source and Dokka documentation jars accompany the SDK. Native
resources have SHA-256 checksums; Gradle dependency locks and verification metadata
pin the release graph. The compatibility workflow uses Java 17/Jena 5.6 and Java
21/Jena 6.2 while emitting Java 17 SDK class files. Nix builds include the host's native
library. Ordinary builds and tests do not publish artifacts. [Releases](#releases)
describes publication to Maven Central.

### JavaScript bindings

`crates/sparkles-node` is a separate Cargo workspace with its own lockfile. The
`js/` pnpm workspace contains `@sparkles-rdf/common`, `@sparkles-rdf/engine` and
`@sparkles-rdf/client`. Node 24 is pinned for these tasks.

```sh
pnpm --dir js install --frozen-lockfile
mise run node:build         # host addon and TypeScript packages
mise run node:test          # all three suites
mise run node:test:common   # shared contracts
mise run node:test:client   # remote protocol with a debug server
mise run node:test:engine   # native addon and lifecycle tests
mise run node:lint          # default-feature and feature-free native checks
mise run node:client:gen    # regenerate from docs/openapi.json
mise run node:client:check  # verify generated types are current
mise run node:fmt:check
```

`scripts/node-native.sh` builds into the root `target` directory and stages the host
addon under `js/engine/native`. Its default is release mode; `NODE_PROFILE=dev` uses
the debug build. `SPARKLES_NODE_NATIVE` selects an explicit addon path. The package
loader also resolves a platform-specific npm package. Generated addons and package
archives are ignored by Git. `mise run node:lock` refreshes the native lockfile.

The runtime suite checks transactions, cancellation, worker cleanup, streams, RDF/JS
terms and adapters. It also runs the test suites that `@rdfjs/data-model` and
`@rdfjs/dataset` publish, on the term factory and on the engine's dataset. The second suite is
synchronous, so a worker thread runs the engine for it. RDF/JS publishes no suite for the
`Source`, `Sink` and `Store` interfaces, and `rdfjs-store.test.mjs` checks them against the
specification. Packed-package checks install concrete archives into a fresh
project and compile a consumer of their published declarations. The remote client has
protocol and streaming-parser tests, and its generated administrative types are
checked against the OpenAPI document. The release workflow builds the native target
matrix and runs runtime checks. [Releases](#releases) describes publication to npm.

The `*.property.test.mjs` files under `js/client/test` and `js/engine/test` make random
sequences of calls with `@anomaly/tear` and check them against a model. Their seed is fixed.
`PBT_SEED` and `PBT_MAX_RUNS` choose other sequences, and `PBT_REPLAY` repeats a failure
from the token in its report. Most engine properties run on
`js/engine/test/fixtures/memory-addon.cjs`, a stand-in for the native addon in JavaScript,
so they need the TypeScript build alone.

## Rust HTTP client models

`mise run client:types` regenerates the checked-in administration models in
`crates/sparkles-client/src/types/generated.rs` from `docs/openapi.json`.
`mise run client:types:check` checks the generator's schema edge cases and verifies
that the generated file is current. The local gate runs that check, and the client's
route contract tests also check regeneration. These development checks require
Python 3 and the pinned toolchain's rustfmt. Library builds do not run the generator
or read the OpenAPI file.

The generator follows the selected models' references and records a digest of those
schemas in its output. Unsupported schema shapes fail generation. Response models
keep unknown object members, open JSON maps and extensible strings for enums.
The additive methods preserve the existing JSON methods and `call_json`. Their
public models and method signatures belong to the Rust client API covered by
the published-crate checks in [item 60](ROADMAP-DETAILS.md#tier-1-now).

## Benchmark scripts

[BENCHMARKING.md](BENCHMARKING.md) documents the harnesses, modes, outputs and
measurement limits, including local and cloud regression comparisons.
[BENCHMARKS.md](BENCHMARKS.md) contains published results and their methodology. This
section covers the two scripts that measure indexed group commit, which
[X09](specs/X09-group-commit-by-default.md) section 17.9 specifies.

### Indexed group-commit harness

`scripts/bench-indexed-commit.py` compares the ordinary writer with group commit on
datasets that carry full-text, spatial and embedding indexes. It runs on a quiet Linux
host, and its `--help` describes the matrix and the pilot overrides. It takes an
externally built Sparkles binary and the standalone client built from
`scripts/write-bench.rs`. Both alternatives use the same binary, and the ordinary writer
sets `SPARKLES_GROUP_COMMIT=off`.

The harness holds the host's heavy lock and runs each server in a user systemd service
with a 12 GiB memory limit and no swap. Its CPU lists need to match the host's topology.
The full protocol uses both dataset sizes and five ABBA blocks, and a smaller pilot only
checks the harness and estimates the runtime.

| Concern | How the harness handles it |
|---|---|
| Fresh state | Every run starts from a fresh store copy. Fixtures, seeds, store copies and raw results are flushed to disk outside the writer interval, so preparation writeback does not leak into a measurement. |
| Correctness | It checks indexed answers and every acknowledgement against the recovered history, saves individual latencies and checks a cold reopen after each run. |
| Text and spatial indexes | It saves executed plans and requires a completed `TextSearch` or `SpatialScan` operator, with a ready spatial index and no fallback. A broad geometry count checks every write, and a selective typed-WKT window, which receives one write every 150 changes, checks spatial-index publication. Both are checked live and after a cold reopen. |
| Embeddings | The worker calls a deterministic local provider. Seeds finish their provider work and are compacted offline with a vector rebuild, and a cold validation checks the source and derived counts before each timed process. Offline maintenance runs in services with the server's memory and CPU limits, and timed writes run the normal embedding and graph workers. The harness checks the worker's own commits, fallback counters and derived triples separately from client receipts. |
| Memory | It resets the server's Linux high-water mark before the client starts and reads it after the client exits, and it samples resident memory with wall timestamps. The reported peak is the larger of the kernel bound and the samples taken within the writer interval. The memory comparison uses the grouped writer's outer bound minus the ordinary writer's sampled lower bound, and a run without interval samples fails. A disposable child first checks that the kernel can reset the peak, and a failed reset stops the measurement. |
| Reader latency | Readers started during the writes keep their full latency, and a timeout fails the observation. |
| Load quality | Each mixed process must reach its offered write rate within five percent, with a maximum schedule lag of 50 ms or two client periods, whichever is longer. Lag is measured at each request's start, after connection readiness. |
| Offered rate | Without a supplied rate, an unpaced calibration block chooses 80 percent of the slowest writer throughput. With `--slow-sync-ms`, the slowest throughput is capped at the rate each ordinary calibration process would sustain if every commit synchronization took that long, which is the drive's slow state. The rate is validated on both alternatives before the acceptance processes start and stays fixed for the matrix. Calibration results never enter acceptance summaries. |
| Drive state | Before each process starts its server, a probe times 64 write-through writes of 4 KiB and 64 writes with `fdatasync` on the store's device, and the result records both medians. `--drive-probe 0` turns the probe off. |

With `--compare-binary`, the harness runs the grouped path of `--binary` and of the
other build in A, B, B, A blocks instead of the two commit paths of one build, and
judges no gate. Such an A/B of mixed loads needs a fixed `--write-rate`, which the
calibration validates on the grouped path of both builds. A mixed process of either
build that misses its offered rate or its schedule lag fails the run with exit status 3,
after `load-checks.json` and `completed.json` record which processes missed. Each result
names its variant and binary.

Writer latency is the client's HTTP request and response interval, so it does not
isolate engine execution or storage synchronization. Latencies, elapsed times and
throughput keep nine decimal places. The client's optional `--request-timings` file
records each attempt's client index, timed or warmup status, wall and monotonic times,
latency and HTTP status, with status zero for transport failures. The client never
resends a request after losing its response, and it writes the file after the writer
interval. Writer thread names carry their zero-based client index. A failed threshold is
recorded as a failure in the result, and the harness still completes the data and
cold-recovery checks before it moves to the next process.

### Campaign report

`scripts/bench-indexed-report.py` summarizes finished campaigns of that harness. For
every scenario it prints the median and range of each metric with the ordinary writer and
with grouping, the ratio of the two medians, and the ratio between neighbouring processes
of each ABBA block. For the serial and writer scenarios it also prints the mean time of a
commit synchronization, read from each process's server counters. For the serial
scenarios it prints the engine overhead, which is the mean request latency less that
synchronization time. A drive whose flush latency changes between processes moves the
synchronization column, and the overhead column shows whether the two writers still
differ once that change is taken out. The pass and fail marks come from the harness's
own `gate-summary.json`, which keeps the verdicts as first written. The report also
judges the serial and four-writer throughput thresholds on the ratios between
neighbouring processes, as X09 section 17.9 defines them, and prints those verdicts on
separate lines.

## Batch gate

`mise run premerge` and `scripts/premerge.sh` run the same ten checks before the batch
gate. Two checks run at a time by default. The command
`mise run premerge --jobs 3 client-ts client-rust doc-paths` runs three checks together.
Each check writes a log under `.artifacts/premerge/`. A failed prerequisite stops its own check while the
independent checks continue. The managed target stays leased until the graph exits.

Premerge checks that the TypeScript and Rust clients match `docs/openapi.json`, that
the Cargo.lock files of the Python, Node.js and JVM binding workspaces resolve as they are,
that every planned Python binding in `crates/sparkles/bindings.toml` is on the parity
test's deferred list and no deferred key is stale, and that the third-party licence files
match the Cargo locks. It evaluates Nix pins when Nix is installed and runs the
documentation and script tests. The Rust notice check needs no UI build. The separate
`licenses:ui:check` compares the built bundle with its checked-in notice. Each failure
names its fix. Even for a subset, `--fix` regenerates the clients, lock files and
licence files in order before any check starts and lists the files to commit. If a
generator fails, premerge reports the failed repair and stops before the checks.

The batch gate before a push runs `scripts/ci.sh --jobs 1`, `test:w3c`, `test:shacl`,
`test:shex` and the plain and encrypted spill matrices on the build hosts rather than the
laptop, each only when the batch's changes call for it, as
[Checks a batch selects](#checks-a-batch-selects) describes. The nightly gate runs all of
them with `--force` on `origin/main`. `scripts/gate/gate.sh <rev>` pushes the commit to the
host's bare repository `~/gate/repo.git`, starts the run and waits for it. On the host each run is a
systemd user unit `gate-<name>` in the detached worktree `~/gate/wt-<name>`, where the name
is the first eight hex digits of the commit. The unit holds `~/gate/.lock`, which is the
same file as `~/lanes/.heavy.lock`, so gates and the heavy work of lanes on that host take
turns. Its memory cap is the smaller of 24 GiB and the host's RAM less 2 GiB, with 2 GiB of
swap. On a Boat worker the cap is the 12 GiB job that qualification admits, as
[remote executors](REMOTE-EXECUTORS.md) describes, and the worker's user slice allows no
swap. A passing run removes its worktree, and a failing one keeps the sources and drops the
build directories.

The CI half retains its task logs and summary in `ci-receipts` under the gate output
before cleanup. While its original managed-target lease is held, the normal Rust `test`
task also copies the actual nextest XML into
`ci-receipts/junit/test/<profile>/junit.xml`, together with the target's adjacent MBX
metadata when present. The versioned `junit/manifest.json` records the capture source,
selection, profile, original task exit and hashes of the copied bytes. Failed tests keep
their actual report. A report unchanged since the task started has unproven generation;
its presence does not show that the cached task executed again. This retains the primary
normal test report, rather than every intermediate report from the feature matrix.

`ci.exit` keeps the original CI result. The separate `ci-receipts.exit` fails if a
selected Rust task has no retained report or evidence cannot be copied and verified.
Not-selected tasks, tasks that never started and selections with no Rust packages are
recorded separately. No replacement XML is generated for a missing report. Compiler
cache directories are not a store for validation evidence.

For older revisions that reuse a passing Rust test task, its replayed log names the gate run that
produced the report and gives the hash of that run's JUnit manifest. The current
manifest records the same reference. The `ci-receipts` step verifies the source
manifest, its passing test result and the hashes of its retained files on the CI host.
At least one report must have been created or changed during the source test task.
The check looks in archived output if the gate name has since been used again. A missing
or changed source still fails evidence retention even when the cached task passes.
The gate does not rerun that task automatically. Use `gate.sh --full <rev>` to run
the checks again if a cached pass has an invalid origin. An error while recording the
origin fails the gate's test task before mise caches a pass. Custom gate run names
must start with a letter, digit, underscore or hyphen for JUnit origin recording.

`scripts/ci.sh` runs on the primary host, which is `GATE_PRIMARY` or the first gate host.
When the batch needs a conformance step, the steps run on a second gate host for the same
commit, the first one that is free: its heavy lock is free, it runs no gate unit and it has
the disk for a conformance half. The conformance half takes about 18 minutes and the ci
half about 45, so the gate's critical path is the ci half alone. With no free host the
conformance steps run on the primary host after ci, and `--helper H` names a helper to
queue on whether or not it is free. Each host keeps its own lock, mbx cache and queue. The
gate hosts cannot reach each other over ssh, so the laptop merges the halves when it
waits, fetches or prints the status. The merged directory has one `steps.txt` that names
the host of each step and one `gate.exit` that is 0 only when both halves pass. A fetch
after both halves finish also copies the merged files back into the primary host's
`~/gate/out/<name>/`. When an SSH helper cannot be reached at the start, the primary host runs
every step in sequence and its `progress.log` records the fallback. An explicitly
selected Boat helper fails closed without crossing providers, and an uncertain start
keeps its recorded intent for reconciliation.

| Invocation | Effect |
|---|---|
| `gate.sh <rev>` | Pushes and starts the gate, waits for it, fetches the merged results and exits with the gate's code. |
| `gate.sh --no-wait <rev>` | Pushes and starts the gate, then returns, for agents with bounded waits. |
| `gate.sh --status <rev>` | Prints each half's progress, steps and last memory sample. The last line is `active` while either half runs. |
| `gate.sh --fetch <rev>` | Copies and merges the results into `.artifacts/gates/main-gate-<name>-<host>/` of the main checkout. |
| `gate.sh --hosts` | Prints each host's lock state, number of gate units and free GiB, and whether that meets the disk floor of a whole gate or of a conformance half. |
| `gate.sh --host wally <rev>` | Runs ci on wally, with the conformance half on a free configured helper. |
| `gate.sh --host wally --helper none <rev>` | Runs the whole gate on one host. |
| `gate.sh --base origin/main~3 <rev>` | Selects the checks from the changes since the merge base of `origin/main~3` and the commit. The default base is `GATE_BASE` or `origin/main`. |
| `gate.sh --host wally --link-only <rev>` | Runs only the server artifact link check on the named host, which needs podman. |
| `gate.sh --full <rev>` | Runs every check with `--force` and no selection, as the nightly gate does. |
| `gate.sh --cargo-jobs 6 <rev>` | Sets `CARGO_BUILD_JOBS` to 6 on every host of the run. |
| `gate.sh --auto <rev>` | Splits when both hosts are idle and otherwise runs the whole gate on the idle host that has the disk for it. With no idle host it puts ci on the shortest queue and splits only onto a helper whose queue is no longer. |
| `gate.sh --jobs 2 --tag j2 <rev>` | Passes `--jobs 2` to `scripts/ci.sh` and names the run `<short>-j2`, so it can run beside a default run of the same commit. |

The tag also applies to `--status` and `--fetch`. `GATE_HELPER=none` turns the split off,
`GATE_HELPER=<host>` always splits onto that host, and a `GATE_HELPER` that does not
resolve exercises the unreachable-host fallback.
`GATE_PRIMARY` changes the default primary host. The results directory names the host that
ran the ci half. A gate that the older driver started has no record on the laptop, so the
status and fetch look for its out directory on each gate host and use the newest.
`~/.local/bin/wally-gate.sh` on the laptop is a wrapper that runs this script from the main
checkout, so older invocations keep working.

Atlas and Forge are identical machines reserved for benchmark work. Forge is the
canonical benchmark host and runs no gates, builds or tests. Atlas can take a gate only
as an explicitly permitted quiet migration fallback, with no benchmark using or reserved
on it. Prefer local build hosts and Boat overflow for other work.

`SPARKLES_BENCH_HOST` names the canonical benchmark host and defaults to forge. The
driver drops that host from `GATE_HOSTS`, whose built-in default is wally, and refuses
it even when `--host` names it. The default helper is the first gate
host other than the primary. Settings may also be lines in
`~/.config/sparkles/gate.env`, and the environment takes precedence over that file.
The driver's configurable host list does not override the placement policy. Keep Forge
excluded and check Atlas reservations before admitting a gate.

The driver installs `scripts/gate/remote/gate-start.sh` and `gate-inner.sh` on each host
under `~/gate/bin/v-<hash>/`, named by the hash of their contents. A new version therefore
never rewrites a script that a queued or running gate is reading. The host also needs
`~/gate/suites` with the conformance suites, `~/gate/conformance.env` and the pytest venv
`~/gate/py-venv`. `scripts/gate/setup-host.sh <host>` creates them, copies the suites from
wally through the laptop and checks linger, mbx and free disk.

Every gate enforces a disk floor — 110 GiB by default (the room a cold workspace build
needs on a Boat worker), configurable via `GATE_NEED_CI_GB`, `GATE_NEED_CONF_GB` and
`GATE_BOAT_MIN_FREE_GIB`. Before starting, the driver checks free space under each host's
home directory and warns without collecting (another job or benchmark may hold the host).
Under the heavy lock before building, an SSH host runs `mbx gc` with `gc.min_free_size`
raised to the floor and a Boat worker runs its disk cleanup; if still short, the gate
exits 4 with `disk-below-floor` in `outcome` (`outcome-conf` for the conformance half, and
a merged exit 4 if every failed half hit the floor). SSH gates still create their worktree
before acquiring the heavy lock ([ROADMAP.md](ROADMAP.md), item 762).

For scheduling without collecting, `--auto` and helper selection count a host as having
room at `GATE_MIN_FREE_GB` (40 GiB) for a whole gate and `GATE_MIN_FREE_HALF_GB` (20 GiB)
for a conformance half. `gate.sh --hosts` reports `room-for-whole` / `room-for-half` or
`whole-after-gc` / `half-after-gc`; hosts that need GC on each start evict more cache
between gates.

Each run sets `CARGO_BUILD_JOBS` from its host's gate memory cap, the cap in GiB less one,
halved, between 2 and 8. That gives 5 jobs at a Boat worker's 12 GiB cap, 6 jobs on a host
with 15 GiB of RAM and a 13 GiB cap, and 8 jobs on a host with a 24 GiB cap. A Rust test build at 4 jobs peaked at about 9 GiB of
process memory, and one at 8 jobs ran the ci half about 18% faster than at 4 on a host with
a 24 GiB cap. `--cargo-jobs N` sets the jobs for every host of a run.
`GATE_CARGO_JOBS_HOSTS`, a space-separated list such as `hostA=6 hostB=8` in the
environment or the configuration file, sets them per host, and `GATE_CARGO_JOBS` sets them
for the hosts that list leaves out. The value is recorded in `progress.log`.

### Reruns of failed tests

When the ci step of a gate fails, `scripts/gate/remote/test_retry.py` reruns each failed
Rust test once, alone, before the conformance steps start, and the gate passes if every
rerun passes. It does so only when the evidence shows that the failure belongs to a few
tests and to nothing else. The ci step must have run to its end. Its exit must be 1,
which is `scripts/ci.sh`'s own failure exit, its log must end with `CI failed: test`,
and the retained `summary.txt` must list exactly the tasks that the gate selected, each
in a final state that agrees with its state file. A ci step that was killed, stopped or
interrupted, or that left a task waiting, running or skipped, is never forgiven. Every
other ci task and the shared prerequisites must have passed. The retained JUnit manifest
must record a fresh report of the failed `test` task for the gate's commit, and
nextest's final summary must be complete, with its failed and timed-out counts equal to
the failures in the report. The worktree must still be at the gate's commit with no
tracked change and no untracked file outside git's ignore rules, both before the reruns
and after them. There must be between 1 and `GATE_RETRY_MAX_FAILURES` failures, 8 by
default, which is above the largest number that recent gates recorded for a
load-sensitive failure and far below a real breakage.

Each test runs with `mbx nextest run --no-capture --retries 0` and an exact binary and
test filter, under one lease on the managed target, within `GATE_RETRY_SECONDS` in all,
2400 by default, and at most 900 seconds each. Each rerun gets a new empty `TMPDIR`, and
`target/tmp`, which tests reach as `CARGO_TARGET_TMPDIR`, is emptied before it, so
scratch that the failed run left behind cannot make the rerun pass. Other ignored paths
in the worktree and state outside it, such as a service the test talks to, are not
reset, so a test that depends on such state can still be forgiven. Each command runs in
its own session. When it runs out of time, or the gate stops the helper, every process
left in that session gets SIGTERM and then SIGKILL after 20 seconds, which also reaches
the test processes that nextest puts in their own process groups. A rerun passes only
when its own JUnit report lists exactly that test as passed and its log shows no
workspace crate compiled. A failed nextest run ends the `test` task before its doctests,
so the doctests of the task's packages run next. When all of these pass, the run writes
`ci.forgiven`, with one line for each flaky test, and `steps.txt` gets a `FLAKY` line
under the ci step.

`ci.exit` keeps the original result, and the gate's verdict skips it only when
`ci.forgiven` exists and `test-retry.exit` is 0. Any other outcome, including a rerun
that fails, times out or matches no test, leaves the ci step failed. `test-retry.txt`
gives the reason and the outcome of each rerun, and `test-retry/` holds each rerun's log
and JUnit report beside the first run's evidence in `ci-receipts`. The nightly gate uses
the same rule. A test that the gate forgave belongs on the list of
[known flaky tests](#known-flaky-tests) once it recurs.

### Timing cohort

Some tests assert a wall-clock bound, such as a lock held for under 5 ms while writes run
or an answer within 4 s, and other work on a loaded gate host breaks those bounds without
any change to the code. They form the `host-timing` test group of `.config/nextest.toml`,
where one override names each test exactly. The batch gate sets
`SPARKLES_TEST_EXCLUDE_GROUP=host-timing` for its ci step, and `scripts/changed-crates.py`
then adds `!group(host-timing)` to the one filter that the `test` task passes to nextest,
so the group leaves the gate's pass/fail run, the nightly gate's included.
Lane CI, GitHub's CI and every other run of `mise run test` still run these tests.

The group runs after the gate with `mise run test:timing-cohort`, alone and one test at a
time, on one dedicated worker that runs no other job. `scripts/timing-cohort.py check`
compares each test's time with the worker's thresholds and reports a test that failed,
timed out or ran past its threshold. It also reports a test that the group selects and
the report lacks, lists twice or marks skipped, a qualified test that the group no longer
selects, and a nextest run that ended badly with no failing test, since each of these
means that a test the gate leaves out did not run. A regression writes `regression.md`
with a roadmap row for a fix-forward item, and it does not block the push.

Each run records its identity in `run.json`, which carries a version. The identity holds
a unique run ID, the commit, the worker, the compiler, the build configuration, nextest's
exit status and the tests that the group selected. The build configuration covers the
Boxington version, each environment override of Cargo's and the compiler's flags and
profiles, such as `CARGO_ENCODED_RUSTFLAGS` and `CARGO_PROFILE_*`, the manifest's profiles
and a hash of each Cargo configuration file that applies. `SPARKLES_TIMING_WORKER` names the
worker, such as `boat:bx_ID`, and defaults to the host name. The thresholds come from
three or more runs at `origin/main` on the idle worker with
`scripts/timing-cohort.py qualify RUN RUN RUN --out FILE`, which sets each test's
threshold to its slowest time plus three times the spread of the runs, and to at least
1.5 times the slowest. Qualification refuses a run directory given twice, a repeated run
ID, runs from more than one commit, worker or build configuration, and a run that does
not report each selected test exactly once with a pass. The thresholds file keeps the
accepted runs' identities, and a check of a run from another worker or build
configuration exits 2 and asks for a new qualification. `SPARKLES_TIMING_THRESHOLDS` or
`--thresholds` names that file. Each run's results go to
`.artifacts/timing-cohort/<time>-<commit>/`.

### Checks a batch selects

`scripts/gate/gate.sh` passes the gate host the merge base of the commit and `--base`
(default `GATE_BASE` or `origin/main`). The host runs the commit's
`scripts/gate/select-checks.py`, which maps every file that changed between the merge base
and the commit to the checks it calls for, and writes the choice and its reasons to
`selection.txt` and `selection.log` in the run's out directory. The rules are these.

| Changed files | Checks |
|---|---|
| Documentation, scripts other than the CI scripts, `.github/`, deployment and Nix files | The cheap checks: `fmt:check`, `lint:shell`, `lint:doc-paths`, `api:check`, `test:bench-scripts` and `client:types:check`. These run in every gate. |
| A workspace crate, `testsuite/`, `ui/`, `docs/openapi.json` and the other files that `scripts/changed-crates.py` maps to packages | `lint` and `test` for the packages that read the files and every package that depends on them, through `scripts/ci.sh --changed`. `test:quickstart` runs when the server is among them, `fmt:wasm` when the browser formatter is, and `licenses:check` with any of them. |
| `ui/` | The UI checks. |
| A binding's crate or its own directory and scripts | The gate runs that binding's checks. Node client and engine edits select their own suites, and shared JavaScript inputs select all three. |
| The public surface: `crates/sparkles`, the OpenAPI description and the baselines that `api:check` compares | Every binding's checks. |
| A binding workflow in `.github/workflows` or a release script that only it runs, such as `scripts/py-wheel-test.sh` or `scripts/ci-node-musl.sh` | That binding's checks. The workflows' crate paths keep the rows above, so an engine change does not run every binding. |
| SPARQL parsing, algebra and evaluation in `crates/sparkles-core/src/sparql`, the RDF parsers, the XSD functions, GeoSPARQL, the SHACL, SHACLC and ShEx crates and the suites' own files | `test:w3c`, `test:shacl` and `test:shex`. Unit-test files inside `src` do not count. |
| The streaming executor, the spill files and the W3C harness | The plain and encrypted spill matrices. |
| `Cargo.lock` | `lint`, `test` and `licenses:check` for the packages whose locked dependencies change, and the conformance suites and spill matrices when sparkles-core, the SHACL, SHACLC or ShEx crate is among them. A lock that cannot be compared entry by entry runs everything. |
| `mise.toml` | The ci tasks and conformance suites whose definitions change, or that name a task whose definition changes, directly or not. A change outside the task definitions runs everything. |
| `Cargo.toml`, the toolchain, `.config/`, `vendor/`, `scripts/ci.sh`, `scripts/gate/` and the other CI scripts | Everything. |
| A file that no rule covers, or no changed file | Everything. |

The run then calls `scripts/ci.sh` without `--force`, with the chosen tasks and with
`--changed` when the packages are not the whole workspace. The conformance steps
that the selection leaves out appear in `steps.txt` as skipped. A commit without
`select-checks.py`, or a run without a base, runs every check without `--force`. The Rust
tests of the ci half also run the W3C, SHACL and ShEx suites whenever their packages are
chosen, since the gate sets the suites' directories, so the conformance steps add the
per-suite summaries and the spill matrices. The laptop runs the same selection on the
changed paths to decide whether to start a conformance half at all. The selection covers
a batch's direct effects. The nightly gate covers what it leaves out, such as a server
change that a binding's tests would notice.

`python3 scripts/gate/select-checks.py --base origin/main` prints the selection for the
checkout's `HEAD`, and `gate.sh --dry-run <rev>` prints whether the batch needs the
conformance half and the hosts it would use.

### Batch query screen

The selection also decides whether the batch query screen runs, since the screen times
SPARQL queries against a release build of the server and a batch that cannot change that
build or the screen gains nothing from it. `select-checks.py` prints `screen run` or
`screen skip` with the reason, and `gate.sh` prints `run screen (reason)` or
`skip screen (reason)` before it starts the gate, so the batch's log records the choice.
The rule reads the changed paths, not the selected packages, because a change to the OWL
crate selects sparkles-core's dependents, the server among them, through the dependency
graph without touching query execution.

The screen is skipped only when every changed file is one that cannot reach the server's
query path or the screen. These are documentation, the GitHub workflows, deployment and
Nix files, the test suites' data, the JavaScript and JVM packages, the CI, gate, binding,
licence and release scripts with the script tests, the tests, benchmarks, examples and
fuzz targets at the top of any crate, the unit-test files inside a crate's `src`, and the OWL,
SHACL, SHACLC, ShEx, client, office import, memory import, browser formatter and binding
crates. Any other file runs the screen. That includes the query engine, the server and
every other crate it links, every crate's `Cargo.toml` and `build.rs`, since a manifest
can turn on a feature of a dependency the server shares, `Cargo.lock`, the toolchain, `mise.toml`,
`vendor/`, the UI and the OpenAPI files that the server embeds, the scripts that build
and time the screen, a file that no rule names, and an empty change. `--full` runs it.

### Nightly gate

`scripts/gate/nightly.sh` runs the gate on `origin/main` with `--full`, which runs every
check with `--force` and no selection, on the hosts that `gate.sh --auto` finds idle. It
fetches `origin` first and does nothing when the commit is the last one that passed.
`scripts/gate/nightly.sh --install` installs a systemd user timer on the laptop that runs it
every night at `GATE_NIGHTLY_AT` (default `*-*-* 02:30:00`, a systemd `OnCalendar` value),
and catches up after the laptop wakes. `--uninstall` removes the timer and
`--dry-run` prints the commit and the hosts. The timer's service needs the ssh agent that
the ssh configuration names, so an agent socket at a fixed path, as with an
`IdentityAgent` setting, works where a per-login agent does not.

A full gate, and so the nightly gate, also runs `mise run test:bench-scripts:compare` after
its ci step. It runs the script tests serially with `python3 -m unittest discover` and then
with the parallel runner, one after the other, and fails when their exit statuses or their
counts of tests run and skipped differ. The parallel runner reaches the serial verdict only
under assumptions about the tests that it does not check, which
[Script tests](#script-tests) lists, and this comparison catches a test that breaks one.
The comparison adds about 13 minutes to a full gate, and it runs only on full and nightly
gates, not on a batch gate that selects its checks.

Each run writes a log to `.artifacts/gates/nightly/` in the main checkout, and the gate's
results go to `.artifacts/gates/main-gate-<short>-nightly-<host>/`. The server artifact link
check, described below, writes its own log beside it and its results to
`.artifacts/gates/main-gate-<short>-nightly-link-<host>/`. A pass records the
commit in `last-pass`. A failure writes `FAILED`, with the range from the last passing
commit to the failing one, the failed steps and the merges in that range. A failure is
fixed forward. Bisect the range's merges with the failing step, for example with
`scripts/ci.sh --force <task>` in a worktree of each merge, or with
`gate.sh --full --tag bisect-<n> <merge>` for a conformance step. Then fix the merge that
broke it in a follow-up commit and gate that commit as usual. A batch whose selection
skipped the failing check gets a rule in `scripts/gate/select-checks.py` when the miss is
one the rules should have caught.

The nightly gate also runs the server artifact link check, which builds the release
binary the way the server artifact workflow does and checks it against the glibc 2.28
baseline. The check is `scripts/server-artifact-link-check.sh`. It builds `sparkles-server`
in the pinned manylinux 2.28 image from `scripts/server-artifact-images.json` with
rootless podman and a memory limit, then runs `scripts/server-artifact.py audit`, which
applies the same `parse_elf` check as the packer. A call to a symbol from a newer glibc,
such as `gettid` from 2.30, fails at the link or in that check. The build needs no UI or
Wasm and takes about 12 minutes with the image pulled. `gate.sh --link-only --host H
<rev>` runs it as a gate on one host. The nightly gate picks the first gate host that has
podman from the configured gate hosts, or `GATE_LINK_HOST`, and runs the check before the full gate so
that the full gate finds the host idle. A failure shows in `FAILED` as the `server-link`
step, and a run where the check could not start counts as a failure while the full gate
ran. The batch gate does not run the check.

The other GitHub workflows run on GitHub and not in either gate. Among them are the wheel
tests on several CPython versions and the CI test shards.
`scripts/gate/github-runs.py` prints the newest finished run of each workflow on `main`
with the failed jobs of a failed run. A workflow with scheduled runs gets a second line for
those, so a push or manual run that covers less than a scheduled run does not hide a daily
failure. `gate.sh` prints the report before it starts and warns when
a run failed, and `GATE_GITHUB_RUNS=0` skips it. The nightly gate writes it to
`github-runs.txt` beside its log and copies it to `GITHUB-FAILED` while a run failed. A
failed run only warns and never changes either gate's exit status. A batch that fixes a
red run has to pass the gate while `main` is still red, so a blocking check would stop
the fix from landing. Fix the run in the next batch, or say in the batch why it can wait.

The script also follows failure streaks. Each report works out, from each workflow's
history on the branch, the failed runs since its newest run that neither failed nor was
cancelled, and fetches up to 200 runs when the newest 20 do not reach such a run. A run
that finished late or a rerun that changed its result therefore counts as it now stands.
When there are two or more failed runs, the report writes a roadmap row draft to
`.artifacts/gates/github-streaks/drafts/` in the main checkout and prints its path. A
versioned record beside each draft names its repository, branch, workflow and failed
runs, and each report extends it. A streak that shares a failed run with a record already
has its draft, so a streak opens one draft, and a streak that ended between two reports
opens none. A record closes only when the fetched runs include the run that ended its
streak. Add the drafted row to the roadmap with the next free number. The script
never edits the roadmap, commits or pushes, an error in following the streaks only
prints a line, and `--no-streaks` turns them off.

## Continuous integration

The workflows in `.github/workflows` run on standard GitHub-hosted runners, which are free
for public repositories: `ubuntu-24.04` for Linux x86_64 with 4 vCPUs and 16 GB,
`ubuntu-24.04-arm` for Linux arm64 and `macos-15` for macOS arm64. Since runner time is
free, the workflows split their work into parallel jobs to shorten the wait for a push,
rather than to save runner minutes. Two repository variables can move the Linux x86_64
jobs of same-repository events to larger paid runners, as
[Larger runners](#larger-runners) describes. `actionlint` checks the workflow files.

`ci.yml` runs on pushes to `main`, tags matching `v*`, merge groups, pull requests
and manual dispatches. Only pull requests can skip ordinary Rust jobs. Linux is the production
server platform. Ordinary runs validate the default server and keep binding feature
contracts unchanged. The stripped-server compatibility matrix is opt-in through the
manual **compatibility-features** input.

| Job | What it runs |
|---|---|
| Checks | Formatting of the Rust, UI, JavaScript and shell sources, shellcheck, the cited doc paths, the benchmark scripts' tests, the license notices, the generated TypeScript client against `docs/openapi.json`, the API compatibility inventory and checker fixtures, and the UI's build, type check and unit tests. It compiles small tooling fixtures and leaves the workspace crates unbuilt. |
| Clippy | Clippy with warnings as errors on the workspace, on the formatter's wasm32 build and on the three binding crates with and without their default features. |
| Build tests | Three jobs build disjoint parts of the workspace with `scripts/ci-test-archive.sh`. The `rest` job also packages the debug server. |
| Doctests | The workspace's doctests, which nextest does not run. They run in parallel with the three test builds. |
| Test | Standard runners use archive shards and a separate timing job. Large runners run tests in place. |
| PKCS#11 mutual TLS | SoftHSM signs client handshakes for `sparkles-tls` and the debug CLI. The job checks the peer certificate and requires the CLI handshake to complete. |
| Jena clients | Jena's own HTTP clients against the debug server binary (`mise run test:jena-clients`). |
| CI result | Fails the run when an ordinary job that had to run was skipped, failed or was cancelled, since GitHub counts a skipped job as a success. When a change cannot affect the Rust jobs, it expects them to be skipped. The jobs that only a manual run can add, which are Features and the other platforms, report their own results. |
| Features | A manual run with **compatibility-features** checked runs six jobs through `scripts/test-features.sh`, compiling and testing the split server crates (`sparkles-openapi`, `sparkles-lsp`, `sparkles-runtime`, `sparkles-http`, `sparkles-server` and, when MCP features are selected, `sparkles-mcp` and `sparkles-assist`) with the default features off and one feature set each. They build apart from the archive and restore the test build's cache. |

The unit tests of `sparkles-core` and of `sparkles-owl` each compile as one crate for minutes
and use most of a runner's memory, so in one job they compile one after the other. The three
parts compile them at the same time on separate runners. `rest` excludes exactly the packages
of the other two parts, so a new package joins it without a change to the workflow. Built
alone, `sparkles-core` would lose the features that other packages enable on it, so the script
reads its workspace feature set from `mbx tree` and passes it to the build. Each part keeps its
own caches, and the doctests and the feature jobs restore those of `rest`. Each build job
adds only 2 GiB of swap, where the Doctests job adds 16 GiB, because a large swap lets overlapping compiles thrash for the whole job limit
instead of ending in an out-of-memory kill with a log. GitHub's image may enable swap of
its own, so the step prints the runner's memory and swap to record the total, and
`scripts/ci-memory.sh` tracks RSS across the split graph to guide job-limit or staging
adjustments.

`scripts/ci-swap.sh` adds the swap as a file in the root file system. Some of GitHub's
Linux VMs mount the root on a device-mapper snapshot, so wherever the root is on device
mapper the job's swap is a zram device instead. Under memory pressure the kernel's reclaim wrote swapped pages to a file
on that snapshot, and each write waited on the snapshot's copy pool, which apparently
needs memory to finish its copies. Every task that touched the root then waited in the
same place, and the VM stopped until the job's limit ended it without a log. `scripts/ci-memory.sh` prints the runner's memory, swap,
load and largest compilers every 30 seconds while the commands run, and they stop at 52
minutes for archive builds or 82 minutes for in-place tests and list the processes left. A run that stalls the runner therefore fails inside
its build step and keeps its log, instead of reaching the job's time limit with no
log.

The transcript import integration test reserves all test slots while it runs in its
shard. It sends a 5 MiB transcript through the real server, whose query deadline stays
at 30 seconds. Other tests resume after it finishes.

Each test shard lists tests that passed on retry in its job summary. A failed test build
reports disk and memory use.

The test jobs fetch the W3C SPARQL and RDF suites, the SHACL and ShEx suites that Jena
vendors and Oxigraph's JSON-LD documents with `scripts/fetch-test-suites.sh`, so the
conformance tests run in CI as they do on a machine with the sibling checkouts. Raising
the pinned commits in that script may need updates to the known-failure lists.

On pull requests the Changes job compares the base and merge trees with rename
detection disabled. For workspace sources, `scripts/ci-select.py` uses the reverse dependencies from
`scripts/changed-crates.py` to select the affected test builds, Clippy and doctests.
The timing tests, PKCS#11 and Jena client jobs follow the `rest` selection. Rust tests also read
UI JSON fixtures and the JVM and Node sources named by the binding parity check.
Pull requests confined to ordinary documentation, website, deployment or Nix files run
Checks and CI result alone. Shared inputs, manifests, workflows, unknown paths and
selection errors run all ordinary jobs.

On `main` a running CI check finishes and a newer push replaces the one queued
behind it. The binding workflows do the same for matching pushes. Each runs its
full development configuration on the resulting tree. The main CI workflow compares the API inventory against the last push whose run passed that check.
`scripts/ci-main-base.py` finds this base so the comparison covers replaced pushes.
The run fails when no such push exists. The repository variable
`CI_MAIN_ACCEPTED_BASE` names a reviewed commit to compare with instead, for a repository
without a passing run or after a release baseline update, which the check rejects by design.
That commit must be on `main` and needs no run of its own. Later pushes ignore the variable
once a newer run passes. A manual run on `main` replaces
nothing. Pull request updates cancel earlier checks, while binding release tags remain protected from cancellation. A manual run
with **all-platforms** checked also runs Clippy and the tests on Linux arm64
and macOS. The macOS nextest and doctest shells lower both core-dump limits to zero
before running encrypted library tests. This preparation applies only to those test
processes. The native key-policy test runs before that preparation to exercise the
unprepared host policy. The engine's shared state goes through snapshot swaps, locks and channels, and
its relaxed atomics are counters and flags, so the risk of a fault that only arm64's
weaker memory ordering or macOS would show is low. Pushes run the selected Linux x86_64
jobs, while Windows storage tests run separately on a daily schedule and on manual
dispatch.

The binding workflows, `python-wheels.yml`, `node-packages.yml` and `jvm-bindings.yml`,
run on pushes to `main` and pull requests that touch the binding or a crate it builds on,
leaving out those crates' tests, benches and examples. Such a run builds the binding in
the dev profile and tests it on Linux x86_64 only, in one job. The Node workflow also
tracks the default-feature server and its dependencies for the remote client test, which
runs in a second job beside the addon's. On ordinary pushes and pull requests, that job
can reuse a tested standalone binary from `main` when only `js/` changes and the compiler
and platform match. This fixture reports an unknown commit. A cache miss builds the
server with its default features. The workspace test binary enables extra features. Shared
core patch fixtures also trigger the Python wheel tests that read them. Pull requests also run
the JVM compatibility matrix. The matrix and JAR assembly run in parallel after the native
artifacts are available. Release tags and manual runs build and test every platform in the
release profile. Every job has a timeout, so a hung job stops instead of running for GitHub's
default six hours.

Jena 6 removed the query builder's initial-binding API. Its compatibility run skips
that API's test, and the Jena 5 run keeps it. The remaining small-query tests run on both
versions. Substitution tests remain separate because their semantics differ.

`windows-storage.yml` runs the store, disk, catalog and backup library tests on
`windows-2025` daily at 04:43 UTC and on manual `workflow_dispatch`. It excludes the
workspace and temp directories from Windows Defender when available, disables dev LTO,
and overrides `sparkles-core` to `opt-level = 0` without test debug info to shorten
Windows build times. Two runners split the tests in one nextest archive by count.
Windows-specific priorities start the long compaction and branch history tests early.
The build caches only dependencies through `Swatinem/rust-cache` and
prunes superseded `v0-rust-windows-storage-` entries on `main`.

`advisories.yml` scans the dependencies that a release ships for known advisories. It runs
daily at 05:40 UTC, on manual dispatch, before a server release or a package is published,
and on changes to the files it reads. The [Dependency advisories](#dependency-advisories) section describes its policy.

`nix.yml` warms the Linux binary cache daily and on pushes to `main` that touch
build inputs. Manual dispatch runs the broader matrix. Pull requests do not start
the workflow. On packaging changes, `server-artifacts.yml`
evaluates the Nix packages and images for both Linux architectures, and its daily schedule
and manual dispatch build and test them. The [Nix](#nix) section describes the build set.

### Dependency advisories

`mise run audit:advisories` runs `scripts/advisories.py`, the command of `advisories.yml`.
It compiles no project code, and it needs the network. The batch gate does
not run it, because its answer changes without a commit.

| Source | Scanner | Findings that fail the scan |
|---|---|---|
| `Cargo.lock` and those of `sparkles-ffi`, `sparkles-py` and `sparkles-node` | `cargo-audit` against the RustSec database | Vulnerabilities of any severity and unsound crates. Unmaintained and yanked crates are reported. |
| The vendored `spargebra` and `oxrdfxml` | `cargo-audit` on the release that each copy was made from | The same as for the lockfiles. |
| `ui/pnpm-lock.yaml` and `js/pnpm-lock.yaml` | `pnpm audit --prod` against the npm registry | Moderate, high and critical advisories. Low and informational ones are reported. |
| The npm packages in the UI bundle | `pnpm audit`, limited to the packages in `THIRD_PARTY_LICENSES-UI.md` | The same as for the npm lockfiles. |
| The Debian packages of the container images | `grype` on the `base` stage of the `Dockerfile` | Vulnerabilities that Debian has fixed in a newer package. The others are reported. |

The fuzz targets, the website's build tools and the binding benchmark harness ship in no
release, so their lockfiles are listed as unshipped in the script. A test fails when a
tracked lockfile outside `testsuite` is in neither list.

Svelte and SvelteKit are development dependencies that `--prod` leaves out, although their
code is in the UI bundle. The UI build writes `THIRD_PARTY_LICENSES-UI.md` from the packages
it puts in the bundle, and CI compares the two, so the scan takes the names and versions
from that file. It stops when a version there is not in the lockfile. A finding lists the
affected versions that are in the bundle or among the production dependencies.
The list also contains Vite and Rolldown, which add small helpers to the bundle. An advisory
for the development server of Vite therefore fails the scan until Vite is updated or an
exception accepts it.

The images use Debian 13, which has regular security support, and the scan covers that
default only. An image built with `DEBIAN_RELEASE=bookworm` needs a scan of its own.
Neither OCR library limits the choice, since PDFium and ONNX Runtime need glibc 2.28 at
most. [X12](specs/X12-release-engineering.md#debian-release-of-the-images) records the
comparison of the two releases.

The image scan needs Docker or Podman. It builds the `base` stage without the layer cache,
so it sees the packages that a release would install at that moment. Every image starts from
that stage and adds no Debian packages, which a test checks. Debian can publish a fixed
package for one architecture before the other, so the workflow scans the amd64 and arm64
images on a native runner each, with `--image-only`. Its last job reads both inventories
with `--images` and stops when one is missing or holds the packages of another
architecture. A finding names its architectures, and it fails when Debian has fixed it
in either. A local run scans only the architecture that its host builds, so it does not
replace the workflow before a release.

The settings of the host do not change the result. The script removes the environment
variables that configure `grype` and `pnpm`, gives `grype` an empty configuration and
`cargo-audit` an empty Cargo home, and sets the audit level of `pnpm` itself. `pnpm` does not
read the user's `.npmrc` or its global `rc` file, so a registry or proxy set there does not
apply to the scan.

The scan exits with status 1 when a finding needs a decision and with status 2 when a
scanner could not run, so an unreachable registry never counts as a clean result.
`.artifacts/advisories/report.json` records the findings, the date of each database, the
commit of the RustSec database, the time of each registry query and the versions of the
Debian packages. The workflow keeps the report, the image inventories and the scanners' own
output as artifacts for 90 days.

A server release waits for the scan before it builds anything. The publish jobs of
`python-wheels.yml`, `jvm-bindings.yml` and `node-packages.yml` also wait for it, so a
finding without a decision stops every registry upload. The scan of a tag runs beside the
builds of those three workflows.

The `owner` in the `[policy]` table of `.github/advisory-exceptions.toml` triages a failed
scan. The first choice is to update the dependency in every lockfile that holds it. When
no fixed version exists or shipped code cannot reach the defect, an `[[exception]]` entry
accepts one advisory for one package in the lockfiles it names. A vendored crate is named by
its manifest, and the images are named by `Dockerfile` with a CVE id and a Debian package.
The entry records an owner, a rationale and the dates it was added and expires, at most 90
days apart. The scan fails when an exception expires, when it is dated after the current UTC
day and when it no longer matches a finding, so stale entries are removed.
`python3 scripts/advisories.py --check-policy` checks the file without the network.

An advisory for a vendored crate is checked against the patches in its `PATCHED.md`. When a
patch already fixes the defect, the exception names that patch in its rationale. Each
`PATCHED.md` also records the last review of the patches against the published release.
Repeat that review when the copy moves to another release, by comparing the copy with the
archive from crates.io and checking that every difference has an entry in the file.

`advisories.yml`, the workflows that publish packages, images and releases, and the
`binding-tools` action pin their actions to commits and name the tag of each in a comment. A
test checks this. To update one, read the changes between the two commits, resolve the new
tag with `gh api repos/OWNER/REPO/commits/TAG --jq .sha`, and change the commit and the
comment together. To update `cargo-audit` or `grype`, change its version in the script and
copy the digest of each archive from the release's asset list.

The scan has two limits. PDFium and ONNX Runtime in the OCR image are release archives that
no scanner here matches, so their pinned versions need a manual check against the
advisories of Chromium and ONNX Runtime. Vulnerabilities that Debian has not fixed do not
fail the scan at any severity, so the owner reads them in the report before a release.

### Larger runners

The compile-heavy Linux x86_64 jobs take their runner label from the repository variable
`SPARKLES_RUNNER_LARGE`. These jobs are Build tests, Doctests, Clippy, the server candidate build and
the branch builds of the JVM natives, the Node addon, the Node client's test server and the
Python wheels. Checks, the archive shards and the other Linux x86_64 binding jobs
take theirs from `SPARKLES_RUNNER`. Doctests also use that label when the large runner is unset. A job uses `ubuntu-24.04` when its variable is unset, for a fork pull
request, for a binding release tag and for a manual run with **github-hosted** checked.
Short jobs such as Changes, Jena clients and the installed server smoke tests always run on
GitHub's runners, as do arm64, macOS and every publishing job. The workflows treat each
value as an opaque label, so any provider that registers runners for the repository works.

The test binaries find the server binary, the UI and their fixtures by paths fixed when
they compile. When the build and a test shard run on runners with different checkout
paths, the shard links the build's path to its own checkout, which needs `sudo` and
assumes one job at a time on a machine, as on ephemeral runners. A job on a runner with
at least 24 GiB of memory adds no swap, and a job that adds swap removes it at the end. On a runner that
refuses a swap file or a zram device, the job warns and continues. The server candidate
uses a 32 GiB large runner for parallel builds. Its container allows 30 GiB of RAM and
up to 4 GiB of swap when the host has swap. Cargo runs one compiler job for each CPU on
the large runner. The GitHub-hosted fallback uses four CPUs and 14 GiB of RAM. It runs
one Cargo job to keep the ThinLTO build within that memory limit. The candidate build
logs the cgroup memory limit, peak and event counters before and after the build step.

No workflow uses a remote build cache, so a build job needs no OIDC token. Every job keeps
its caches in GitHub Actions, which serves self-hosted runners as it serves its own. Boat
bills per second of runner time, while GitHub's standard runners are free for this public
repository.

Boat runs each job in a fresh Ubuntu 24.04 virtual machine with Docker, passwordless
`sudo` and 4 GB of swap. Its machines are in Germany, Finland and France, so a job may wait longer for
GitHub's cache to restore and save. Its CI needs
the $20 plan, and the `boat-xlarge` size needs the $100 plan. The $20 plan starts 12 jobs
a minute, 60 an hour and 200 a day. A job over the minute limit waits, and a job over the
day limit fails. To set it up, the owner of the repository runs these steps.

1. Start a Boat plan, then run `boat ci connect` and choose the repository in GitHub.
2. Allow this public repository's runs with `boat ci public kclejeune on --users kclejeune`.
   Boat refuses public-repository jobs by default, which also keeps other people's pull
   requests off it.
3. Set `SPARKLES_RUNNER_LARGE` to `boat-xlarge` for server artifact candidates. It has
   16 vCPU and 32 GiB. Other jobs that use this variable can also use `boat-large`,
   with 8 vCPU and 16 GiB. Set these values under Settings, Secrets and variables,
   Actions, Variables. `SPARKLES_RUNNER` can also be set to `boat` or `boat-large`.

Fork pull requests never reach Boat, because every label expression falls back
to `ubuntu-24.04` unless the pull request's head repository is this one.

### Caches

GitHub Actions installs the pinned `jdx/mr-boxington-action` after the toolchain from
`rust-toolchain.toml`. CI uses Boxington 2.5.1, including the compiler shims and the
checksum-verified container downloads. Intel macOS builds that version from source.
The local `mise.toml` default stays at 1.29.1 to match the qualified Boat worker profile.

Every workflow runs Boxington in the action's local mode, with no remote cache and no OIDC
token. In `ci.yml`, `MBX_TARGET_VIEWS` is 0, so the target is a plain directory in the checkout. Two
caches carry the build between runs, and each covers what the other cannot.

`Swatinem/rust-cache` saves the Cargo registry and the target directory without the
workspace crates' own outputs. Cargo's fingerprints then find every dependency fresh, but
a fresh checkout makes every workspace source newer than its fingerprint, so Cargo
compiles every workspace crate again. The rust-cache key holds the job kind, the compiler
version, the root workspace's lock file and manifests and the Cargo, Rust and Boxington
environment variables. The cleanup before a save keeps the root workspace's dependencies,
so the binding crates' own dependencies come from the object store below instead. Clippy
keeps one cache for each platform. Each Build tests part keeps another, and the doctests and
the manual feature jobs restore that of `rest` without saving. The manual arm64 and macOS test jobs keep a
cache for their own platform. A run saves only on `main` and only when no entry has its
exact key, so a new entry appears when the lock file, the manifests or the toolchain
change. `MBX_BUILD_SCRIPT_EXECUTION` is 0, because Boxington's build-script launchers
name a binary in the target's profile directory that the cleanup removes.

`actions/cache` saves Boxington's object store, which finds a compiled crate by the hash
of its inputs, so a workspace crate whose sources and dependencies did not change is
restored instead of compiled. Clippy and Build tests each save their store under the
commit on `main`, and every run restores the latest store saved for its job kind, its
platform, the Boxington version and the toolchain. The doctests and the feature jobs
restore the test build's store. In the test builds a stored workspace crate also carries
rustc's incremental state, so a changed crate compiles from the state that the last run on
`main` saved instead of from nothing. Boxington does not store test harnesses, so a change to a
crate's unit tests compiles that harness from nothing. Rust 1.99 keeps that state for the crates at `opt-level = 1`
only when their link-time optimization is off, so these jobs set `CARGO_PROFILE_DEV_LTO` to
`off`. This turns off the thin LTO between the parts of one crate and makes the stores larger.
Before a save, `mbx gc` trims the store's compiled
outputs to `MBX_GC_MAX_SIZE`, which is 6 GiB for `rest`, 1 GiB for `owl` and 3 GiB for `core`
and Clippy. The outputs and state of `rest` take 5.1 GiB, and with a limit of 3 GiB most of its
crates lost their state. The link cache is off, since it would add every test binary to the
store.

Pull requests, fork pull requests and runs on other branches restore both caches from
`main` and save neither. The test build's three target entries take about
1.2 GB together, including the Cargo registry, and Clippy's about 0.6 GB. Each commit adds about 4 GB of test stores, of which
`rest` is 2.9 GB, and a Clippy store of 0.2 to 1.0 GB. All the workflows' caches together do
not fit in GitHub's default limit of 10 GB, so the repository's cache limit must be 20 GB. The extra
room holds the old and the new stores until the older ones are pruned. Each
workflow that saves these caches ends with a `prune-caches` job on `main`, which runs
`scripts/gha-cache-prune.py` after the saving jobs. The script keeps the newest store and
the newest rust-cache entry of each job kind and platform and deletes the older ones.
Without it every push would add a full set next to the previous one, and the
repository cache would evict entries that the next runs restore, including the test
build's.

The binding workflows use the same caches, with keys that
also name the platform and the build profile. The development builds of the JVM natives and the Node addon run on
the runner and use both caches. Their rust-cache entry is kept for each platform and
profile, and its cleanup keeps the binding workspace's dependencies. In the development profile the JVM build compiles
the library and UniFFI generator together. JAR assembly and compatibility tests download
the Kotlin sources generated from the Linux x86_64 library in the same run. The Linux wheels build in a
container and cache only the object store. Pushes to `main` save development
stores on Linux x86_64 with a 2 GiB limit. Release tags and manual runs build the
release profile on every platform.

Linux release containers reuse Cargo downloads. JVM and Node containers also keep
up to 512 MiB of Boxington objects each. The Alpine addon keeps Rustup and pnpm
downloads. A manual release build on `main` seeds the binding caches for tags.
The key separates each package, architecture, libc, builder digest and toolchain,
and changes with the dependency locks. Only runs on `main` save these caches.
Targets and unpacked incremental state stay out of the cache. The server builders
cache only crate downloads and the clean runtime containers mount no build caches.

Each main push adds a store of about 0.6 GB for the wheel, 0.55 GB for the addon and 0.5 GB
for the natives, and the addon's and the natives' target entries are about 0.9 and 0.6 GB.
With `ci.yml`'s entries and the workflows' small tool caches, the newest set takes 11 to 13 GB.
A push that saves every store keeps the old and the new stores together until its
`prune-caches` jobs run. If the total passes the repository's limit, GitHub evicts the entries that
were used longest ago.

Native build commands and shell build scripts call `mbx` directly. Maturin and napi builds
use the supported Cargo shim because those tools invoke Cargo themselves. CI keeps its
tested Boxington version pinned, including checksum-verified container downloads. Other
client versions may miss cache entries or lack features used by these build scripts.

With `SPARKLES_RUNNER_LARGE` set, each selected build runs nextest in place under
its target lease. The `rest` job runs the timing group separately with one test
thread. If a test fails, the job still uploads both JUnit reports and the debug
server. The PKCS#11 and Jena checks run when the server upload succeeds.
Doctests run directly in a parallel job on the same class of runner.

Fork pull requests, runs with **github-hosted** checked and runs without a large
runner use archives. Each build holds its target lease until nextest writes its archives
under `RUNNER_TEMP`. The `sparkles-core` and `sparkles-owl` shards split their respective
archives by test count. For every other package, `rest` lists the tests once and
assigns whole binaries to three archives by test count weighted with the slow-test
priorities in `.config/nextest.toml`. Each shard downloads only its own archive.
The timing archive contains the binaries with timing tests. Complementary group
filters keep the other tests in those binaries on their regular shards.
The build also packages the debug `sparkles` binary for the client tests.

The Linux wheel, JVM and Node build containers install the pinned Boxington
version from checksum-verified portable binaries. They use a separate compiler
shim directory and turn the link cache off. Cache files return to the runner's
ownership before a save.

Local builds use Boxington's default learned incremental reuse and managed targets.
CI uses Boxington's CI defaults, which disable learned and Cargo incremental reuse
unless eager reuse is explicitly selected. No eager policy is forced for disposable
runners. Production profiles, compiler optimization and linker selection stay unchanged.

Mise tasks that use compiled outputs after a build internally wrap the downstream
command with a small Cargo subcommand, `sparkles-task`. It keeps the workspace's
managed-target lease alive for the full command, including benchmarks, binding
tests and browser tests. Each such task also builds what it consumes inside that
lease, since a build made by a dependency task in an earlier lease can be collected
before the task starts. `scripts/ci.sh` takes the lease itself for the whole run.
Collection cannot remove their target files while they run. Regression checks cover
collection both without and with the lease, for a single task and between two
`scripts/ci.sh` tasks. Mise's cached validation keys also include the effective non-secret
Boxington build policy, so changing a global linker or incremental setting reruns
a check. Raw benchmark evidence still needs to be retained in its immutable record
before temporary build data is collected.

Gradle and pnpm retain their existing caches. Hermetic Nix builds retain their
Crane dependency artifacts and Nix binary caches. The dev profile keeps line tables for
workspace crates and disables dependency debug information. The doctests add 16 GiB
of swap and the test build 2 GiB to a runner with less than 24 GiB of memory, as a zram
device where the root is on device mapper.

## Releases

### Language packages

A stable `vX.Y.Z` tag starts the Python, JVM and Node.js workflows alongside the
server release. A manual run builds and tests candidates without publishing.
Publication requires a tag push on the history of `main`, matching workspace,
chart and package versions, and one changelog entry with Format and Compatibility
sections. The `py-vX.Y.Z`, `jvm-vX.Y.Z` and `node-vX.Y.Z` tags can retry one
registry at the same commit as the canonical tag. Prefer rerunning failed jobs
so the original tested archives remain available.

Each registry has a separate GitHub environment and publication queue.
One publication runs at a time per registry and up to 100 can wait in its queue.
Restrict its deployment tags and configure required reviewers before enabling the
corresponding repository variable.
The publish job starts only after a clean [advisory scan](#dependency-advisories) of the
tagged commit. The publisher checks the SHA-256 manifest, creates GitHub attestations tied to
the source commit and workflow, and verifies them before upload. It retains the
manifest and Sigstore bundle. It checks the
whole registry version before writing. Matching files are skipped and a conflict
stops the release. A rebuilt archive with different bytes needs investigation.

For PyPI, configure a pending trusted publisher for `sparkles-rdf` with
`python-wheels.yml` and the `pypi` environment. Set `PYPI_PUBLISH=true`.
The workflow uploads the missing abi3 wheels and source distribution with
trusted publishing and PEP 740 attestations.

For npm, reserve the `sparkles-rdf` organization and set `NPM_PUBLISH=true`.
Bootstrap new packages with a narrowly scoped `NPM_TOKEN` in the `npm`
environment. Configure `node-packages.yml` and that environment as trusted
publisher for all eleven packages, then remove the token. The eight native
packages precede the engine. The publisher checks SHA-512 integrity and
requests provenance for each upload. A backfill uses a version-specific tag
when `latest` already points to a newer release.

For Maven Central, verify the `io.github.kclejeune` namespace and set
`MAVEN_PUBLISH=true`. Store the Portal token in `MAVEN_USERNAME` and
`MAVEN_PASSWORD` in the `maven` environment. Publish the signing key's public
part and set `MAVEN_SIGNING_KEY` to the armored private key and
`MAVEN_SIGNING_PASSWORD` to its passphrase. Java 17 and 21 run the staged
Fuseki bundle before the publisher signs the SDK, native libraries, classifiers,
bundle and metadata. The Central Portal validates a single user-managed deployment.
Check its contents before releasing it in the Portal.

A retry within the same run reads the saved Central deployment ID. A separate
`jvm-vX.Y.Z` run, a retry without a receipt or an uncertain upload requires a
Portal check. If a deployment exists, set `MAVEN_DEPLOYMENT_ID` in the `maven`
environment to resume it. The name must match the version and manifest digest.
A partial public release blocks a new upload until Central finishes propagating.

If the Portal confirms there is no deployment, clear `MAVEN_DEPLOYMENT_ID` and
set `MAVEN_CONFIRMED_ABSENT` to the run ID and attempt number separated by a
slash, for example `123456/2` for the first rerun. Set it before approving the
publisher job or rerunning the failed job. Clear the recovery variable after
use. A later attempt needs its own Portal check.

`package-smoke.yml` checks public packages weekly and on demand. PyPI and npm
also invoke it immediately after publishing and on a GitHub release. Central
requires separate approval, so the GitHub release event skips Maven. After
releasing in the Portal, select Maven and the version for a manual smoke run.
The staged JVM check requires the local manifest. Public checks verify the
publisher's GitHub attestations against the release commit and workflow before
running the installed packages without a GitHub token.
The npm check compares the integrity hashes of the packages selected during
installation with the attested tarballs, including the native addon.
The smoke programs insert ten triples and check SELECT and ASK on Linux, macOS
and Windows on both architectures. Alpine exercises the Python and Node.js
musl builds. Hosted publication and installation evidence remains outstanding.

### Server artifact candidates

The read-only `server-artifacts.yml` workflow runs on demand, daily and for
changes to the packaging files. Changes to the engine, the UI and the Cargo and pnpm lock
files wait for the daily run. New pushes to `main` cancel superseded candidate builds of earlier pushes. Tag and
manual runs each have a separate concurrency group. The six archives cover GNU
and static musl on x86_64 and arm64 Linux, Apple silicon macOS and Windows x64. A dedicated manylinux x86_64 job
builds the UI and formatter Wasm once and checks that generation left the checkout
clean. All six native builds can then start in parallel. Linux installation and image
checks start as soon as their own archive is ready. Windows validation runs alongside
packaging. Collection waits for all six targets and Windows validation. Release
preflight starts the advisory scan and candidate builds together. Both must pass
before publication.
Each verifies the digest of the downloaded assets before compilation. The GNU x86_64
builder also checks the UI tool versions against the producer before recording them.
Native builders package the same UI, generate
documentation and separate debug symbols. The collector rejects missing targets,
wrong executable architectures, mismatched commits or lockfiles and invalid checksums.
Each installed server answers SELECT and ASK queries and reopens a persistent dataset.
The Docker jobs exercise health checks and queries in both variants on both Linux
architectures. The OCR image also ingests a one-page PDF without model inference.
They repeat these checks on a Debian 12 base and upload only the Debian 13 images.

The `nix-image` job evaluates `sparkles`, `sparkles-cli`, `image` and `image-ocr` for both
Linux systems on every run. Daily and manual runs also build them, check the version of the
two binaries and apply `scripts/server_image.py` to both images. They keep the images as the
`nix-images-amd64` and `nix-images-arm64` artifacts for seven days. The job is not part of
publication, which uses the audited GNU binary in the Debian images.

The candidate build runs Boxington in local mode and saves no store. A saved store took
about 3.4 GB of the 10 GB repository cache and pushed the CI test build's caches out. It
shortened the build step to about 22 min from the 35 min of an empty store on GitHub's
runner ([ROADMAP.md](ROADMAP.md), item 1078).

The outer `server:artifact` task activates the same pinned wasm-bindgen CLI as
`ui:wasm`, so the packer can record its version after the formatter task exits. A
regression keeps both task pins equal to the wasm-bindgen version in Cargo.lock.

The nightly gate builds the release binary in the same builder image and runs the same
ELF audit, as [the nightly gate section](#nightly-gate) describes.

The image digests in `scripts/server-artifact-images.json` identify the builder and
clean runtimes. Update a digest only after reading its official registry metadata and
repeating baseline and installed acceptance. A GNU candidate must use only the
baseline system libraries, have no runtime search path and require no GLIBC version
newer than 2.28. A Nix or Forge binary does not establish that baseline. The default
OCR and embedding features remain enabled, while model execution requires separate
configuration and is outside the installed query smoke.

Linux embedding workers obtain their kernel thread ID through `syscall(SYS_gettid)`
when adjusting priority. This preserves per-thread scheduling on the glibc 2.28
baseline, which predates the glibc 2.30 `gettid` wrapper. The kernel task ID remains
distinct from Rust and POSIX thread identifiers.

The following packaging regressions compile nothing and run no container.

```sh
mise run test:server-artifact
```

Inside the pinned builder job container, run the following command with
`SPARKLES_ARTIFACT_BUILDER_IMAGE` set to that exact image reference. The source tree
must be committed and clean, and the output directory must be new.

```sh
mise run server:artifact -- .artifacts/server-candidate
```

The archive contains generated documentation, both license notices and an unsigned
build record. `SHA256SUMS` covers the archive, separate debug archive and external
records. The packer checks the GNU debug link against the separate debug file before
assembly. A checksum proves file integrity relative to its checksum file, without
proving who built it. Effective feature reporting in `--version` remains open.

Pull the runtime image named by the checked-in pins separately. Then run the smoke
with the archive, checksum file, exact version, runtime key and a new output directory.
The controller never builds or pulls an image. It verifies the checksum before
extraction, uses an unprivileged container with a read-only distribution and a new
writable data directory, and removes its containers even after startup failures.
The caller must have a nonzero host UID and GID. A root caller is refused before
Docker execution, and receipts record the selected numeric user for both processes.

```sh
mise run server:artifact:smoke -- \
  .artifacts/server-candidate/sparkles-0.1.0-x86_64-unknown-linux-gnu.tar.gz \
  .artifacts/server-candidate/SHA256SUMS 0.1.0 rocky8 .artifacts/server-smoke-rocky8
```

Repeat with `debian11` and a separate output directory. The Debian and Alpine
checks mask `/etc/ssl` without setting private CA paths. Rocky Linux uses its
native store. Each container has a 1 GiB memory limit, no extra swap, a
256-process limit and one CPU.

### Publishing the server

A manual `release.yml` run defaults to a dry run. A stable `vX.Y.Z` tag must name
a commit on `main`. The workspace, binding manifests and chart must agree with the
tag. The matching `CHANGELOG.md` entry needs `Format` and `Compatibility` sections.
The [server release preflight](../scripts/server_preflight.py) checks these inputs
before the builds. The [advisory scan](#dependency-advisories) must also pass before the
builds start. Binding publication uses its own workflows, whose publish jobs wait for the
same scan.

Set the repository variables `SERVER_PUBLISH=true`, `DOCKERHUB_IMAGE` to the
Docker Hub namespace and image name, and `DOCKERHUB_USERNAME` to the publisher.
Store `DOCKERHUB_TOKEN` in the protected `server-release` environment. The GitHub
token publishes the mirror under `ghcr.io/kclejeune/sparkles` and the Helm chart
under `oci://ghcr.io/kclejeune/charts/sparkles`. Grant the workflow package write
access to both repositories. Configure immutable patch tags and a 30-day cleanup
rule for `sha-*` test images. Clearing the dry-run input on `main` publishes only
commit-tagged test images.

Both standard and `-ocr` variants use the audited GNU binary and run as uid 10001.
The publisher pushes each tested manifest by digest and verifies the immutable
version index. Retry failed jobs with the original candidate artifacts. An
existing index must contain exactly the two tested platform digests. An existing
chart must match the packaged bytes. The draft contains server archives, debug
companions, the chart, `SHA256SUMS` and a Sigstore bundle.

The maintainer publishes the draft after checking the workflow results.
The publication event triggers the installed checks. Both architectures must
verify the attestations and run the same image digests before the publisher
advances the minor and `latest` tags. Only published stable releases count
towards those tags. Weekly and manual install checks leave tags unchanged.

Verify a downloaded archive against the signed checksums and GitHub provenance.
Replace the example version and target with the selected release.

```sh
gh attestation verify SHA256SUMS --bundle SHA256SUMS.sigstore.json --repo kclejeune/sparkles
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify sparkles-0.1.0-x86_64-unknown-linux-gnu.tar.gz --repo kclejeune/sparkles
gh attestation verify oci://ghcr.io/kclejeune/sparkles:0.1.0 --repo kclejeune/sparkles
```

## Engineering invariants

### Changing an on-disk format

`crates/sparkles-core/src/formats.rs` declares every kind of file Sparkles keeps, the
version it writes and the versions it reads, and every settings file with its version
member. A change to a file's format starts there. Its module documentation describes the
four kinds of change, from an additive member that needs no version to an upgrade step
in `crates/sparkles-core/src/migrate.rs`. A new file kind or settings file is added to
the registry in the same commit that first writes it, and its reader refuses a newer
version through `FileKind::check` or `formats::check_settings`. A change that an older
release would misread also raises `minimumReader` before the first file in the new form
is written ([`commit::require_reader`](../crates/sparkles-core/src/commit.rs)).

A store checks every settings file of a dataset against the registry when it opens the
dataset, before it writes any file, so a settings file from a newer release refuses the
whole dataset. A settings file that a release rewrites through a typed struct drops the
members that struct does not know, so an additive member of such a file must be safe to
lose when an older release rewrites the file, or the change needs a `format` bump.
`dataset.json` keeps unknown members on a rewrite, and so do the files that the server
writes as raw JSON values.

`testsuite/formats/<label>/` holds databases written by earlier commits or releases,
made by `scripts/format-fixture.sh BIN LABEL` with that release's binary. The tests
`crates/sparkles-core/tests/integration/formats.rs` and `crates/sparkles-server/tests/integration/cli_formats.rs`
open every fixture, compare its recorded answers, write, compact and restore its
backups. A change that breaks a fixture inside the window needs a reader for the old
form or a migration step, not a new fixture.

### File locks

Persistent stores, offline migrations, the offline restore swap and the catalog hold an
exclusive file lock through their owned cleanup. The lock guard explicitly unlocks
before closing its descriptor, so an unrelated child between fork and exec cannot delay
reopening the database or the data directory. Store fields
that own writers must be declared before the lock guard so their destructors finish
while exclusion still holds.

## Nix

The flake is built on flake-parts, rust-overlay and crane, with the toolchain from
`rust-toolchain.toml`. It provides:

* **Packages:**
  * `sparkles` (default): the binary with the UI and the formatter's WebAssembly module
    embedded, the third-party licenses and notices and the OpenAPI description in
    `share/doc/sparkles/`, shell completions for bash, zsh and fish, and man pages.
  * `sparkles-cli`: the same binary without the UI, so the build needs no Node.js.
  * `image` and `image-ocr` on Linux: scripts that stream the server's container images
    ([Nix images and binaries](USAGE.md#nix-images-and-binaries)).
  * `sparkles-ui`: the static UI build.
  * `sparkles-fmt-wasm`: the formatter's WebAssembly module, which `sparkles-ui` builds in.
  * `sparkles-py`: the Python package for nixpkgs' `python3`, built into an abi3 wheel by
    maturin. The wheel is in its `dist` output.
  * `sparkles-ffi`: the JVM bindings' native library in `lib/`, with the Kotlin that its
    `uniffi-bindgen` generates in `share/uniffi`.
  * `sparkles-jena`: the JVM library's jar in `share/java`, built by Gradle offline with the
    host's native library inside. Its Maven dependencies are pinned in
    `nix/jvm-deps.json`, which `mise run jvm:nix-deps` refreshes through
    `gradle.fetchDeps`.
  * `sparkles-node-native`: the host's Node-API library in `lib/`.
  * `sparkles-node`: npm archives for the JavaScript packages, the host addon and
    their pinned runtime/type dependencies.
* **Other outputs:**
  * `overlays.default`;
  * a dev shell;
  * `checks`:
    * the packages;
    * `sparkles-tests`, which runs the unit tests of the engine and the facade
      (`cargo test -p sparkles-core -p sparkles --lib`);
    * `fmt`, which runs rustfmt over the workspace, `crates/sparkles-py` and
      `crates/sparkles-ffi` and `crates/sparkles-node` as `mise run fmt:check` does;
    * `python-bindings`, which builds `sparkles-py` and runs the pytest suite on the
      installed package;
    * `node-bindings`, which installs the packed JavaScript packages offline and
      checks their runtime behavior and declarations;
    * on Linux, `jvm-bindings`, which builds `sparkles-jena` and runs its tests and the
      Java sample's tests offline;
    * `ui-licenses`, which checks that `THIRD_PARTY_LICENSES-UI.md` matches the UI build;
    * on Linux, a NixOS VM test of the module behind nginx;
    * on Linux, `home-module`, which builds the Home Manager module's files for a test user
      and checks that the CLI reads them;
    * on Linux, `ui-e2e`, which runs the Playwright UI tests against the release binary
      in nixpkgs' headless Chromium, inside the build sandbox on 127.0.0.1;
    * on Linux, `jena-clients`, which runs the Jena client tests against `sparkles-cli`
      with nixpkgs' `apache-jena` and JDK, inside the build sandbox;
  * `nixosModules.default` (see [Deploying on NixOS](USAGE.md#deploying-on-nixos));
  * `homeModules.default` (see [Home Manager](USAGE.md#home-manager)).

```sh
nix run github:kclejeune/sparkles -- serve --data ./data
nix build .#sparkles         # the release binary, in result/bin/sparkles
nix build .#sparkles-cli     # the same binary without the UI
nix build .#image && ./result | docker load       # sparkles:<version>
nix build .#image-ocr && ./result | docker load   # sparkles:<version>-ocr
nix flake check          # packages + NixOS VM test (Linux, needs KVM) + UI end-to-end tests
nix build .#checks.x86_64-linux.ui-e2e -L   # only the UI end-to-end tests
```

### Binary cache

`.github/workflows/nix.yml` builds `releaseCache.<system>` on native `x86_64-linux`
and `aarch64-linux` runners daily at 02:43 UTC and on pushes to `main` that touch
the workflow or build inputs. This set covers the CLI and its Crane layers, the
WebAssembly formatter and its dependencies, the UI, the `sparkles` wrapper and
the `image` and `image-ocr` streaming scripts with their runtime closures.

Manual dispatch builds `cacheable.<system>` on both Linux architectures and
`aarch64-darwin`. This set includes the server and UI packages, bindings,
[benchmark engines and tools](BENCHMARKING.md#pinned-comparison-engines), the
development shell and checks other than the NixOS VM and UI end-to-end tests.

Both modes use nix-fast-build with `--skip-cached` to skip outputs already held by
a substituter. Only runs on `main` in `kclejeune/sparkles` can publish to
`https://cache.kclj.io` through nimbus. Publishing requires the `NIMBUS_ENDPOINT`
repository variable and the `NIMBUS_AUTH_TOKEN` secret. Other runs only build.

The flake's `nixConfig` names the cache and its key, which Nix uses after asking or with
`accept-flake-config = true`. Machines that build unattended should list the cache in
their own `nix.conf`.

### How the Rust build is layered

Crane builds the CLI in five derivations chained through zstd `target.tar.zst`
archives. Linux uses incremental archives and Darwin uses full archives. Each layer
in [package.nix](../nix/package.nix) builds `sparkles-server` with the same features.
Crane stubs the crates above that layer so Cargo resolves the same dependency graph.

1. `sparkles-deps` builds third-party dependencies with the real `oxrdfxml` patch.
2. `sparkles-deps-foundation` adds the remaining vendored code and workspace crates
   that do not depend on `sparkles-core`.
3. `sparkles-deps-core` adds `sparkles-core`.
4. `sparkles-deps-engine` adds its satellites and the `sparkles` facade.
5. `sparkles-cli` adds the server crates and links the binary.

With unchanged manifests and target layout, a server edit reuses the first four
layers, a satellite edit reuses the first three and a core edit reuses the first two.
Adding a workspace crate or changing a local path dependency requires updating the
matching crate lists in `nix/sources.nix`, where evaluation-time closure assertions fail
before compilation if any dependency is omitted.

`sparkles` and `sparkles-cli` share one binary and all intermediate layers. The Nix build
embeds no UI in the binary, and `sparkles` is a small wrapper that sets `SPARKLES_UI_DIR`
to the UI's store path, from which the server reads the UI at run time. A UI change
therefore rebuilds the UI and the wrapper, and no Rust code. Builds outside Nix, such as
`mise run build` and the Dockerfile, embed `ui/build` in the binary. The `sparkles-tests`
check uses its own `sparkles-tests-deps` layer on top of `sparkles-deps`. It runs the
library tests of `sparkles-io`, `sparkles-evidence`, `sparkles-core` and `sparkles` with
the core test tree and the TriX, evidence and read receipt fixtures.

Production builds exclude only the in-source core test modules listed in
`coreTestModules` in [sources.nix](../nix/sources.nix). The unit test check adds
them back. Each listed file must have a declaration gated by `#[cfg(test)]` and
must be unused by build scripts and compile-time includes. Inline tests and
unlisted modules remain part of the production source.

The JVM native library (`nix/jvm.nix`, `sparkles-ffi`) and the Node-API addon
(`nix/node.nix`, `sparkles-node-native`) are each built in two crane layers from their own
`Cargo.lock`: a third-party dependency layer (`sparkles-ffi-deps` and
`sparkles-node-native-deps`) and the binding derivation itself. Both bindings and the
Python package (`nix/python.nix`, `sparkles-py`) use a strict `lib.fileset` limited to
their transitive `binding-deps` workspace closure and the vendored crates, excluding
`sparkles-server`, `sparkles-fmt-wasm`, server-only crates and unrelated tests. In
`nix/node.nix`, the TypeScript packaging derivation (`sparkles-node`) uses a separate `js/`
fileset so TypeScript edits do not rebuild `sparkles-node-native`.

The production UI excludes colocated Vitest files. Node package assembly excludes the
JavaScript test directories, and the installed-package check reads its smoke scripts
separately. The Python check runs pytest against the installed wheel with its parity
data and fixtures. Only the JVM check includes the Jena client fixtures, contract tests
and sample tests. Editing these test inputs leaves the production packages unchanged.

The formatter's WebAssembly module (`nix/fmt-wasm.nix`) uses the same manifest-only dummy
workspace for its dependency derivation (`wasm32-unknown-unknown` with the `fmt-wasm`
profile from `Cargo.toml`, which `scripts/build-fmt-wasm.sh` also uses). Its second
derivation overlays only `sparkles-fmt`, `sparkles-fmt-wasm`, `sparkles-shaclc`, the
vendored crates and `scripts/build-fmt-wasm.sh` without tests or fuzz targets, so an edit to
another crate or to formatter tests changes neither layer.

Dependency updates need no hash in the Nix files. crane reads `Cargo.lock` and fetches
each crate by the checksum recorded there, so `cargo update` followed by `nix build` is
enough. There are two exceptions. A new version of the `wasm-bindgen` crate needs the same
version of `wasm-bindgen-cli` in `nix/fmt-wasm.nix`, with its two hashes, and the build
stops with a message until they agree. The Python package is built by maturin through
nixpkgs' own Rust hooks, from `crates/sparkles-py/Cargo.lock`, and has no separate
dependency layer. maturin runs cargo itself with PyO3's interpreter settings, so a
dependency layer built by crane would not match its build.

The `.drv` paths show what a change rebuilds. After a change to `crates/sparkles-server`,
`nix path-info --derivation` prints the same path as before for
`.#packages.x86_64-linux.sparkles.cargoArtifacts` (`deps3p`), `sparkles.depsFoundation`,
`sparkles.depsCore` and `sparkles.depsEngine`. After a satellite edit, `sparkles.depsCore`
keeps its path. After a change to `crates/sparkles-core`, `cargoArtifacts` and
`depsFoundation` stay unchanged, together with `sparkles-ffi.cargoArtifacts` and
`sparkles-node-native.cargoArtifacts`. In the same way,
`.#packages.x86_64-linux.sparkles-cli`, which is also `sparkles.passthru.unwrapped`, keeps
its path across a UI, documentation, binding or listed test module change, and
`.#packages.x86_64-linux.sparkles-fmt-wasm` keeps its path across a change to any crate
other than the formatter's runtime sources.

Fine-grained per-crate Nix builds with crate2nix remain under investigation
([ROADMAP.md](ROADMAP.md), item 92, and [X13](specs/X13-per-crate-nix-builds.md)). Until a
matched comparison shows an advantage over the five-layer Crane build, the flake stays on
crane.

## Third-party licenses

[`THIRD_PARTY_LICENSES.md`](../THIRD_PARTY_LICENSES.md) holds the license and NOTICE
files of every crate the binary links on Linux and macOS, with each text included once.
Crates that ship no license file get their license's standard text.
`scripts/third-party-licenses.py` generates the file from `cargo metadata`, so it changes
only when `Cargo.lock` does. Ship it with binaries. The Nix packages install it as
`share/doc/sparkles/THIRD_PARTY_LICENSES.md`.

The script also writes `crates/sparkles-py/THIRD_PARTY_LICENSES.md` for the Python wheel
from that crate's own lock. It lists the crates the extension module links, which are the
engine's and PyO3's. maturin puts it in the wheel's `licenses/` directory with the
project's `LICENSE`, as `pyproject.toml` declares. It writes
`jvm/sparkles-jena/THIRD_PARTY_LICENSES.md` for the JVM library from the lock of
`crates/sparkles-ffi`, and the jar carries it in `META-INF` with the project's `LICENSE`.
Crates that state MPL-2.0 without a license file, such as UniFFI's, get the MPL-2.0 text
that another crate ships. It also writes `js/engine/THIRD_PARTY_LICENSES.md` from the
Node addon's own lockfile. `licenses:check` checks all four Rust notices files.

[`THIRD_PARTY_LICENSES-UI.md`](../THIRD_PARTY_LICENSES-UI.md) does the same for the npm
packages whose code or fonts end up in the embedded web UI. These are CodeMirror,
Cytoscape, MapLibre GL JS and its dependencies, the Svelte and SvelteKit runtime, Vite's
and Rolldown's runtime helpers, and the Fontsource fonts and their dependencies. A
package is listed whether it is a dependency or a devDependency. Build tools that ship
nothing are left out.

A Vite plugin, `ui/scripts/licenses.js`, finds these packages through the bundle's module
graph and the source files of its assets. It reads their license files from
`node_modules` and writes the notices into the build as `licenses.txt`. The server serves
that file at `/ui/licenses.txt`, and the `sparkles` Nix package installs it as
`share/doc/sparkles/THIRD_PARTY_LICENSES-UI.md`. The UI build fails when a shipped
package's license allows none of MIT, MIT-0, ISC, 0BSD, BSD-2-Clause, BSD-3-Clause,
Apache-2.0, Zlib, Unlicense, CC0-1.0, BlueOak-1.0.0 or OFL-1.1, the fonts' license.

The UI notices are a separate file because they change with `ui/pnpm-lock.yaml` and need
the UI build, and because `sparkles-cli` ships without the UI. `mise run licenses` builds
the UI and copies the file. `mise run licenses:check` fails when either file is out of
date. It is part of `mise run ci`, and the flake check `ui-licenses` fails in the same
case.

## API compatibility

X12 defines compatibility for the HTTP description, CLI, public libraries, MCP and
metrics. Before 1.0, a minor release may break a covered contract and lists each
break under its Compatibility changelog heading. A patch release breaks none.
From 1.0, minor releases add without removing or changing existing contracts.
A removal is announced in a minor release and the old form works until the next
major release. Deprecated HTTP routes or parameters are to carry Deprecation and,
when scheduled, Sunset headers. CLI use is to warn on stderr and bindings are to
use their language's warning mechanism. Those warning mechanisms remain unimplemented.

HTTP coverage follows `docs/openapi.json` and includes paths, methods, parameters,
request and response members, status codes and represented error codes. Error-message
prose, private UI routes and baseline members marked `x-sparkles-experimental` are
excluded. Adding that marker to a covered member does not erase protection.
Supported SPARQL and Fuseki behavior follows the existing Jena conformance scope.
Deliberate differences stay in COMPARISON and require a changelog entry when changed.
CLI coverage includes visible command names, aliases, flags, exit codes and explicit
machine output such as `--format json` and `--results`. Human-readable prose is excluded.
The contract records a hidden flag or command with `hidden: true`. A flag added hidden
makes no promise, and a visible flag that becomes hidden keeps its promise, because a
command line that passes it still parses, so only its removal or a change to how it
parses is reported.

The public Rust roots are `sparkles` and `sparkles-client`. Core items reexported
through `sparkles` are covered even though the core crate is internal. Public Python
exports include declarations reexported from `_sparkles.pyi` and exception classes
from `_errors.py`, along with the public query-builder and rdflib modules. Public
protocol methods retain coverage despite underscore spelling. Node coverage includes
common, engine and client package roots and their transitive declaration exports.
JVM coverage includes public package APIs outside `internal`. Native libraries and
JARs still require an exact matching crate and encoding version. That pairing is
separate from public source compatibility and the database reader window.
MCP tool names, input schemas and output members are covered, while descriptions
are excluded. Metric names and label keys are covered, while help prose is excluded.

### Implemented compatibility checks

`mise run api:check` runs the standard-library Python checker fixtures, validates the
versioned tooling inventory and compares the checked-in HTTP description. Python 3.11
or later is required for this developer task and the Rust compatibility tests.
Installed servers and libraries do not require Python for these checks.
The existing OpenAPI freshness test ties the description to source. An additional
Rust unit test compares the generated description against the selected baseline.
Another unit test compares the real built clap tree for the complete standard feature
profile. Stripped builds run serializer fixtures without comparing their optional
command omissions to that standard profile.

`cli_docs` also runs Cargo's built binary against small local stores, file sinks
and loopback HTTP fixtures. The first scenarios cover `query`, `update`,
`check` and `map`. They compare deterministic machine bytes, inspect JSON fields
whose values depend on the run, and assert stderr and process status separately.
Builds without the remote client check the local commands and verify that remote
invocations refuse without contacting the server.

```sh
mbx test -p sparkles-server --test cli_docs scenarios::
mbx test -p sparkles-server --no-default-features --test cli_docs scenarios::
```

| Command | Captured outcomes |
|---|---|
| `version` | The concise, verbose and JSON reports return 0 on stdout. An unsupported format returns 2 with a diagnostic on stderr. |
| `query` | Results go to stdout and optional timing goes to stderr. Empty SELECT and false ASK succeed with status 0. A remote response can leave partial data on stdout and return 1 with a stderr diagnostic. |
| `update` | Local commits and no-change receipts go to stderr with status 0. A local validation refusal returns 3. Successful remote response bodies go to stdout, and a remote write refusal returns 1 with a stderr diagnostic. |
| `check --format json` | A completed report goes to stdout with status 0 for clean, 2 for warnings only or 1 for errors. A failure to open the target returns 1 and prints a diagnostic on stderr. |
| `map` | File rendering writes RDF to stdout or the selected file, with counts on stderr. Successful stored runs write their receipt to stdout, including JSON for remote runs. Both forms of `map run` are exercised alongside `map render` and `map apply`. |

The scenarios also exercise usage errors, which return 2 with diagnostics on stderr.

The manifest `docs/api-compatibility.toml` names the explicit baseline source, feature
profile, package version, files and SHA-256 digests. The current bootstrap names an
unreleased commit. Its HTTP description retains `info.version` of `0.0.0` and is not
a fictitious published 0.1.0 API. CI checks baseline immutability against its explicit
base revision. Initial trust requires the fixed approved bootstrap source and digest,
that source in the current history, and a trusted base on the same ancestor chain.
Shallow or missing history fails proof. The checker never fetches missing Git objects. Missing files, bad versions and an unavailable source commit fail.
The second development baseline at `513dc1c37706` protects additions since
the original bootstrap. The checker reads that commit's HTTP description,
Rust facade exports, parity mappings, binding names and binding sources from Git.
The checker pins the path and digest of the compressed standard CLI capture
and the digest of its parser supplement. It checks
the original CLI exceptions against it. The Rust tests compare the live
command tree to both captures. An exception against the older baseline
cannot waive a change to the newer one.

The source check reads the public modules and reexports in the two Rust
facade roots and rejects new feature requirements for an existing export.
It matches each OpenAPI operation ID to the literal P06 macros
in `crates/sparkles/tests/integration/parity.rs` and protects each library key
and concrete language name in `crates/sparkles/bindings.toml`. A planned
binding may gain a name. Removing a shipped name or marking it as planned
fails. The checker follows Python handle properties to compare the mapped
stub signatures and checks the exemptions in the native parity test. Optional
parameters may extend a Python signature if existing calls remain valid.

Rust tests compile the mapped calls under their features and check core
embedded and client signatures with borrowed, owned and generic inputs.
The Python suite resolves the mapped names on the native extension. The
source checker follows Node getters, nested administration objects and
Kotlin return types to their declaring types. It compares explicit source
signatures. Inferred types and binary compatibility need the release checks.
Repository tests require the binding sources. Only packaged standalone
crates omit the source check.

The checker rejects removed schema names, operations, statuses, content types, parameters and members,
newly required inputs, narrowed input types or enums, widened response types or enums, and
removed documented response values or guarantees. Optional input and response-member
additions pass. Local references, array items, nullable types and combined object schemas
are traversed, while changed ambiguous unions, unknown constraints and security metadata
require review (the checker does not prove general JSON Schema implication).

One shared traversal distinguishes schema positions, named schema maps, named data maps
and literal values:
* Enum and `const` constraints apply together, and unknown validators check reachable
  local reference targets even when the `$ref` text is unchanged.
* Schema annotations are ignored only at schema positions; keys such as `default` and
  `$ref` stay literal data inside `dependentRequired` and other named data maps, and
  example values, link parameters and OAuth scopes remain literal data.
* Known schema positions follow recursive local references and compare covered map-value
  schemas. Specification extensions (`x-`) keep opaque extension context in Paths,
  Responses and Callbacks, while component, property, header, callback and OAuth scope
  names retain their meaning.
* Ambiguous reference-shaped structures under unknown keywords, dynamic references,
  schema resource identifiers and other schema dialects fail explicitly rather than
  passing silently.
* The CLI contract records positional identities, indices, numeric types, delimiters
  and parsing flags. The parser supplement stores defaults by argument name and
  overrides by command path. Process and parser tests cover status codes, the
  port range and conditional local and remote target requirements.

### Reviewing differences and capturing baselines

`docs/api-breaks.toml` accepts exact diagnostic identities with a baseline, target
version, reason and Compatibility changelog anchor. The baseline
`bootstrap-513dc1c37706` accepts HTTP, CLI, Rust and binding entries.
Each baseline requires its own review. Wildcards, stale entries and
unmatched diagnostics fail. Bootstrap changes use the `development` disposition and
`unreleased-compatibility` anchor (forbidden against a released baseline). A pre-1.0 minor
break may use `break` with its release heading; a proven break cannot be relabeled
`nonbreaking-review` (reserved for unknown cases cleared by independent review), and patch
or stable-minor breaks cannot be waived. Major-removal announcements and release baseline
updates remain open in [ROADMAP.md](ROADMAP.md) (item 60).

Baseline regeneration is never an automatic response to a failed comparison. The HTTP
bootstrap must match the selected source's checked-in description byte for byte, and the
CLI baseline is captured from that same source with only the test serializer added
(`SPARKLES_API_CAPTURE` pointing to a new absolute path for
`cli_docs::compatibility::capture_standard_cli_contract` under the full default feature
profile). Review the source diff and captured file before installing it into the immutable
inventory, and hold the managed-target lease if a capture launches compiled binaries
outside `mbx test`.

The binding test suites check the members of the Python `build_info()` and JVM and Node
`buildInfo()` reports. First publication by items 58 and 59 supplies item 60's baselines for
`cargo semver-checks`, released `.pyi` and `.d.ts` comparisons, JVM binary
compatibility and the `release-install` checks. Item 60 retains deprecation
signals and MCP and metrics compatibility checks in
[Wave G](ROADMAP-DETAILS.md#wave-g-evidence-gated-breadth-and-distributed-operation).
