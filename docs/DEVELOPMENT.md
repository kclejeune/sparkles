# Development

This guide covers building Sparkles from source, everyday mise tasks, test and conformance
suites, language bindings, CI, batch gates, releases, Nix builds and third-party licenses.
See [USAGE.md](USAGE.md) for operating the binary, [ui/README.md](../ui/README.md) for UI
development, [specs/README.md](specs/README.md) for feature designs,
[AGENTS.md](../AGENTS.md) for contributor house rules, and [ROADMAP.md](ROADMAP.md) for
work priorities.

Sparkles ships a versioned on-disk format and versioned
HTTP, CLI, Rust, and language-binding interfaces. Readers verify format versions and
refuse unknown versions cleanly, and minor `0.x` releases may still adjust interfaces or
format defaults.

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

[System architecture](reference/architecture/overview.md) explains how these components fit together.

| Path | Role | Jena analogue |
|---|---|---|
| `crates/sparkles-core` | Engine: IDs, vocabulary, indexes, bulk builder, MVCC store, WAL, SPARQL and derived-index lifecycles | jena-core, jena-arq, jena-tdb2 |
| `crates/sparkles-io` | RDF/SPARQL syntax registry, compression codecs, nesting guards, Jena binary/XML formats and parallel/streaming RDF I/O | jena-arq RIOT |
| `crates/sparkles` | Application library: `Dataset`, `Catalog`, admin handles, transport-free `AgentMemory`, `TxnWorker`, canonical `ErrorCategory` and query builder | jena-querybuilder, in-process RDFConnection |
| `crates/sparkles-binding-support` | Shared exports, live events and services for Python, JVM and Node.js bindings | — |
| `crates/sparkles-cli` | Command parsing, dispatch and server startup | jena-cmds |
| `crates/sparkles-server` | `sparkles` executable, allocator, build identity and web UI embedding | jena-fuseki2, jena-cmds |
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
| `crates/sparkles-owl` | OWL 2 RDF graph reverse mapping, EL/QL/RL/DL profile checks and concurrent EL, Horn-$\mathcal{SHIQ}$ and bounded DL classification | jena-ontapi |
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

`rust-toolchain.toml` pins Rust and installs the `wasm32-unknown-unknown` target. Run
`mise install mr-boxington` once on each build host to install the default compiler cache
(compatible releases also work). Check `mbx --version` and ensure child Cargo calls use
its matching shim. Use `mbx build`, `mbx check`, `mbx test`, and `mbx nextest run`
directly; mise tasks wrap Cargo calls made by child scripts and tools (including maturin)
across local build hosts, benchmark hosts, and ephemeral runners while rustup selects the
pinned toolchain.

### Boxington cache, managed targets, and leases

- **Shared cache and target views:** Boxington shares matching compiler outputs across
  projects and worktrees on each host (`target.views` is on by default), managing each
  worktree's default target behind a `target` symlink while keeping active Cargo targets
  and private incremental state isolated. Keep the default cache directory and avoid
  setting `CARGO_TARGET_DIR` or `--target-dir` for ordinary builds (binding tasks keep
  explicit target paths for packaging scripts).
- **Evidence outside targets:** CI logs, review reports, and benchmark results live under
  `.artifacts`, outside managed compiler targets, so `mbx clean` and target collection
  leave them intact.
- **Adoption and inspection:** run `mise run cache:adopt` in an idle checkout to adopt an
  existing target without discarding outputs (`mise run cache:stats` reports usage;
  `mise run cache:gc:preview` previews collection). Never move targets of active jobs, and
  keep isolated targets for controlled benchmarks or long-lived binaries outside a lease
  (see the [managed-target guide](https://mr-boxington.jdx.dev/managed-targets)).
- **Target leases (`mbx sparkles-task`):** Boxington collects whole managed targets when
  budgets are exceeded or free disk drops below `gc.min_free_size`, and only an active
  `mbx` lease protects a target. `scripts/ci.sh` holds `mbx sparkles-task` across the
  entire run; tasks that consume binaries (`jvm:test`, `jvm:build`, `jvm:sample`,
  `node:test:client`, `ui:e2e`, benchmarks, screenshots, and binding checks passing
  `--target-dir target`) build and run inside their own lease. While leased, low-disk GC
  evicts shared cache objects first, though a nearly full disk can still run out of space.
- **Script rules and dangling links:** scratch output not built by Cargo goes under
  `.artifacts`. Scripts running binaries after a build either stay inside
  `mbx sparkles-task` or copy the binary out first (`stage_binary` in
  `scripts/bench-tools.sh`). If collection leaves a dangling `target` symlink, any `mbx`
  build or `mbx sparkles-task -- true` repairs it (`scripts/premerge.sh` runs this before
  its checks).
- **Host independence:** each machine keeps its own cache, and GitHub Actions restores
  caches separately (see the [Boxington setup guide](https://mr-boxington.jdx.dev/setup)).
  The wrapper preserves existing linker settings; linker and incremental experiments must
  record their settings and use separate targets.

### Parallel worktrees on one host

Several worktrees can build on one host at the same time. They share compiled crates when
they resolve the same features, and they compete for memory and disk.

Cargo unifies features over the selected packages, so the selection decides which build of
`sparkles-core` a command needs. Select the workspace and narrow the target to reuse the
builds of `mise run test` and the batch gate:

```sh
mbx test --workspace --test w3c                             # one integration test target
mbx nextest run --workspace --test w3c -E 'test(sparql11)'  # some of its tests
```

- Workspace selection compiles only the units that the named target needs, and each unit
  matches the full workspace test build.
- Package selection with `-p <crate>` resolves features for that crate alone, which usually
  compiles a second `sparkles-core` and part of its dependencies. That form suits unit
  tests, such as `mbx test -p sparkles-core --all-features --lib`, since `--workspace --lib`
  compiles the unit tests of every crate.
- Adding `--all-features` with `-p` enables the features of the named crate and not those
  that the server enables in its dependencies. A `-p sparkles-core` run needs it for the
  tests behind `text`, `geo` and the other optional features, while `--workspace` should
  omit it because it changes third-party features below `sparkles-core` and stops the build
  from matching the gate's.
- Separate workspaces, including the binding crates and `desktop/src-tauri`, repeat the
  root's dev and test profiles so that they reuse its third-party builds. They compile their
  own `sparkles-core` when they enable other features, and
  `scripts/bench-tests/test_binding_sources.py` checks the profiles.

The compiler of the `sparkles-core` test harness alone peaks at about 8.6 GiB, so parallel
builds can push a 32 GiB host into swap. Take the host's heavy lock around builds and test
runs there, with a cap on compiler jobs and memory:

```sh
mkdir -p ~/lanes
flock ~/lanes/.heavy.lock systemd-run --user --scope \
  -p MemoryMax=12G -p MemorySwapMax=2G -p OOMPolicy=continue \
  env CARGO_BUILD_JOBS=4 mbx test --workspace --test w3c
```

The batch gate and `scripts/remote-ci.sh` take the same lock on the hosts where they build,
so run them without an outer `flock`, since a nested acquisition waits for itself.
`scripts/test-partitioned.sh` takes the lock only on remote shares and runs its local build
unlocked, so wrap a local run in `flock ~/lanes/.heavy.lock` when sharing a host with other
builds.

Boxington collects managed targets and then shared cache objects whenever free disk falls
below `gc.min_free_size`, even when the cache is far below its size budget. Every worktree
then recompiles crates that it could have restored. Remove finished worktrees regularly to
keep free space well above that floor. Removal also deletes ignored files such as
`.artifacts`, so copy out any evidence first.

```sh
git worktree list                  # find worktrees whose branches have landed
mbx cache remove <path>            # drop the worktree's managed target and cache claims
git worktree remove <path>         # refuses a worktree with uncommitted or untracked files
git worktree prune                 # clear records of directories that are already gone
mbx settings get gc.min_free_size  # compare with the free space that df reports
mise run cache:stats
```

### Browser formatter and Docker builds

The optional formatter WebAssembly module lets the UI format text in the browser.
`mise run ui:wasm` builds `crates/sparkles-fmt-wasm` into git-ignored `ui/src/lib/wasm/`,
which later UI builds refresh. Without it, the UI formats through `POST /$/format`. Nix
packages and the Docker image always embed it (see
[ui/README.md](../ui/README.md#formatting-in-the-browser)).

The `Dockerfile` builds the Wasm module, UI, and release binary in stages without host
Node, pnpm, or Rust toolchains. `mise run docker:build` builds the `compose.yaml` image
([USAGE.md](USAGE.md#docker)).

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
mise run io:fuzz        # fuzz the RDF and SPARQL results decoders (needs nightly; not in ci)
mise run core:fuzz      # fuzz the index, vocabulary and log decoders (needs nightly; not in ci)
mise run backup:fuzz    # fuzz the backup repository readers (needs nightly; not in ci)
mise run ffi:fuzz       # fuzz the term batch reader of the bindings (needs nightly; not in ci)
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

`mise run ci` validates the default Linux server and binding contracts. Optional-feature
lint and stripped-server tests run only with `--exhaustive-features` or by task name
(this flag also extends named selections and the fast gate).

- **Task runner and logs:** `mise run ci` prepares the UI and TypeScript packages, then
  runs cheaper checks first, logging each task to `.artifacts/ci/logs/<task>.log` and
  live status to `.artifacts/ci/summary.txt`. Every task runs to completion unless
  `--fail-fast` is set (`--jobs N` adjusts parallelism; named arguments run a subset).
- **Binary serialization:** only one CI run may use a checkout at a time. `test`,
  `test:features`, `test:quickstart`, and `node:test:client` serialize regardless of
  `--jobs` because each links `target/debug/sparkles` with different features (for
  example, `test` enables formatter fault injection).
- **Fast CI split:** `fmt:rust:check` and `clippy` check Rust only (`fmt:check` and
  `lint` include frontend checks). Fast CI runs Rust checks alongside `lint:shell`,
  `lint:doc-paths` (`doc:paths`, `doc:links`, `doc:style`), and `api:check`
  (`api:fixtures`, `api:compat`, `api:parity`) in parallel when slots allow.
- **No mise pass replay:** checks execute on every invocation (Boxington, Gradle, and
  pnpm still reuse their caches) because installed modules, Git history, and external
  suites can change verdicts.

On macOS, `mise run test` and `mise run test:cargo` run the native key-policy test before
lowering soft and hard core-dump limits to zero in child shells. For standalone workspace
tests, use the same host preparation:

```sh
(
  set -e
  mbx test --locked -p sparkles-backup --features encryption --lib seal::memory::macos_tests::keys_require_explicit_process_preparation -- --exact
  ulimit -c 0
  mbx nextest run --workspace --no-fail-fast
  mbx test --workspace --doc
)
```

Rust tests run under `cargo-nextest` (`.config/nextest.toml`) with a 10-minute per-test
timeout and line-table-only debug info by default (set `CARGO_PROFILE_DEV_DEBUG=true` for
full variable debug info).

- **Per-crate dev optimization:** the default dev profile uses `opt-level = 0` for
  non-engine crates (`sparkles-openapi`, `sparkles-lsp`, `sparkles-runtime`,
  `sparkles-http`, `sparkles-mcp`, `sparkles-assist`, `sparkles-cli`, `sparkles-server`,
  `sparkles`, `sparkles-backup`). Eleven compute-heavy crates (`sparkles-core`,
  `sparkles-owl`, `sparkles-reasoner`, `sparkles-shacl`, `sparkles-shex`,
  `sparkles-incremental`, `sparkles-graph`, `sparkles-text`, `sparkles-geometry`,
  `sparkles-ontology`, `sparkles-fmt`) override `profile.dev` to `opt-level = 1` with
  line tables, debug assertions, and overflow checks intact
  ([item 190](ROADMAP-DETAILS.md#tier-5-backlog)).
- **Unoptimized engine debugging:** override a single crate while keeping third-party
  dependencies at `opt-level = 2`:

```sh
CARGO_PROFILE_DEV_DEBUG=true mbx test -p sparkles-reasoner --config 'profile.dev.package.sparkles-reasoner.opt-level=0'
```

- **Server crate split and build order:** the server splits across `sparkles-runtime`,
  `sparkles-http`, `sparkles-mcp`, `sparkles-assist`, `sparkles-openapi`, `sparkles-lsp`,
  `sparkles-cli`, and `sparkles-server` (so Git revision or UI changes rebuild only the
  final binary). Locally, `mise run test` runs `mbx test --workspace --no-run --lib`
  before nextest; CI jobs invoke nextest directly to overlap integration and unit builds.
- **Splitting slow tests:** tests looping over independent configurations (such as
  `power_loss.rs` commit modes or `w3c.rs` batch sizes) split into separate tests so
  nextest runs them in parallel, prioritizing slowest tests first via `.config/nextest.toml`.

### Checks of a change

`mise run ci --changed <base>` and `scripts/ci.sh --fast --changed <base>` narrow `lint`
and `test` to workspace packages affected since the merge base of `<base>` and `HEAD`.

- **File-to-package mapping:** `scripts/changed-crates.py` maps changed, uncommitted, and
  untracked files to owning packages (plus shared inputs such as `docs/openapi.json` and
  `ui/`) and expands across reverse normal, build, and dev dependencies. Docs and scripts
  select no packages; shared roots (`Cargo.toml`, `.config/`, `testsuite/`,
  `rust-toolchain.toml`) or unmapped files select the whole workspace.
- **Lockfile and `mise.toml` diffs:** `Cargo.lock` changes select packages whose locked
  dependencies touch modified entries; `mise.toml` changes select no packages when only
  unrelated tasks change. Unparseable locks or other `mise.toml` edits select the whole
  workspace.
- **Narrowed runs:** Clippy runs with `-p` for chosen packages; nextest builds the whole
  workspace (reusing shared cache binaries) and filters with `package()`, followed by
  doctests for chosen libraries. `mise run dev:check:changed [base]` narrows compilation
  too, and `mise run dev:check:server-lean` / `dev:check:http-lean` check `auth`-only
  builds without touching the UI.
- **Remote CI and targeted checks:** run on local build hosts first, using Boat for
  overflow and keeping benchmark hosts idle ([remote executors](#remote-executors)).
  `scripts/remote-ci.sh --host <host> --base origin/main HEAD` runs changed CI (and
  `--premerge <rev>` runs `scripts/premerge.sh`) in one serialized systemd user unit
  holding the heavy lock (`--no-wait`, `--status`, `--fetch`; see
  [remote CI](REMOTE-EXECUTORS.md#remote-ci)).
- **Single remote command (`mise run check:remote --host <host> '<command>'`):** runs one
  command (such as `mbx check`, `mbx clippy --all-targets -- -D warnings`, or
  `mbx nextest run -p <crate> --test <name>`) against the working tree (as a temporary
  detached commit, or `HEAD` with `--commit`) under the commit's pinned `RUSTUP_TOOLCHAIN`
  and `mbx`, logging `rustc --version` and `mbx --version`. It runs through
  `scripts/remote-ci.sh --cmd`, waiting for the host's heavy lock and disk floor.
- **Remote CI exit codes:** besides the check's own exit code, `scripts/remote-ci.sh`
  returns `2` (setup failure), `3` (insufficient remaining time), `4` (admission refusal,
  usually disk below floor), `5` (disk fell below `REMOTE_CI_RUN_FLOOR_GIB` mid-run), and
  `6` (stopped check left processes alive; worktree retained). Disk refusals write
  `disk-below-floor` to `outcome`, and `progress.log` distinguishes harness codes from
  command exits ([remote CI](REMOTE-EXECUTORS.md#remote-ci)).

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

Prefer available local hosts before renting a remote worker. A 16 GiB Boat worker is the
default overflow target: verify aggregate memory, swap, disk, and competing work before
admitting one heavy job per worker, and cap jobs with systemd where available (Boxington
schedules builds without isolating other memory consumers). The
[Namespace profile](#larger-runners) applies only to GitHub Actions.

- **Warm worker discipline:** keep ordinary fix and test iterations on a warm worker
  within its assigned lifetime, recording sandbox ID, environment version, source and
  branch, deadline, and snapshot identity. Run long commands in named units, reconcile
  uncertain launches before retrying, and retain evidence, close processes, and release
  Boxington leases before stopping or snapshotting. Re-verify resumed workers before
  continuing.
- **Credential and seed separation:** development workers and CI runners keep separate
  setup and authentication. Reusable dev and CI seeds carry no credentials or live leases
  and require snapshot and workload verification before reuse.
- **Provider-neutral commands:** `bench:remote`, `bench:remote-writes`,
  `bench:jena-remote`, build hosts, partitioned test shares, and gate hosts all accept an
  admitted `boat:bx_ID` worker ([REMOTE-EXECUTORS.md](REMOTE-EXECUTORS.md)). The batch
  query screen runs on a quiet Intel Core i5-13500 benchmark host as the screen of record,
  while `mise run bench:remote --executor boat:bx_ID --build-host boat:bx_ID origin/main HEAD`
  gives an approximate quick screen on Boat ([BENCHMARKING.md](BENCHMARKING.md)). Retired
  `bench:nsc` tasks are unsupported.

### Fuzzing decoders

The decoders that read bytes from outside the process have cargo-fuzz targets. The README of
each `fuzz` directory lists its targets and what they check.

| Task | Decoders |
|---|---|
| [`io:fuzz`](../crates/sparkles-io/fuzz/README.md) | RDF Thrift, RDF Protobuf, TriX, RDF/JSON and the SPARQL results formats |
| [`core:fuzz`](../crates/sparkles-core/fuzz/README.md) | Index, vocabulary, write-ahead log and record files |
| [`backup:fuzz`](../crates/sparkles-backup/fuzz/README.md) | Manifests, blobs and markers of a backup repository |
| [`ffi:fuzz`](../crates/sparkles-ffi/fuzz/README.md) | Term batches of the bindings |

Fuzzing is opt-in, since it needs a nightly toolchain and cargo-fuzz. The tracked seeds of
the targets also run in the ordinary test suite. The `decoder_corpus` test of each crate
passes every seed, and truncated and changed copies of it, through the checks of its fuzz
target on a thread with a 2 MiB stack. A fixed finding is added as a `crash-*` seed.

After each input the test compares the largest single allocation of that thread with a limit.
This reports an oversized allocation that has already been made and does not prevent it, and
it does not observe other threads. The `sparkles-ffi` test measures no allocations, because
the library sets an allocator of its own. The tests also assert that each versioned file is
refused when it names a version that this build does not read.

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
runs one share locally, and dispatches remaining shares via `--partition slice:K/N` to
hosts listed in `--hosts`, `TEST_PARTITION_HOSTS`, or `~/.config/sparkles/test-partition.env`
(SSH hosts or admitted `boat:bx_ID` workers; `nsc` selectors are retired).

- **Host admission:** busy SSH hosts (holding `~/lanes/.heavy.lock`, running a gate unit,
  load above half their CPUs, or free disk below `TEST_PARTITION_MIN_FREE_GB`, default
  40 GiB) are skipped. `--transport hc` uses a named terminal; plain SSH runs detached so
  shares survive dropped connections. Boat shares verify admission, remaining lifetime,
  and pinned tools without reinstalling toolchains ([ROADMAP.md](ROADMAP.md), item 762).
- **Path-matched staging and results:** because test binaries embed build paths
  (`CARGO_MANIFEST_DIR`, `CARGO_BIN_EXE_*`, `CARGO_TARGET_TMPDIR`), each remote machine
  stages tracked files, `ui/build`, suites, and the archive at the exact same marked
  absolute path (patching ELF loaders when built against Nix). Results land in
  `.artifacts/test-partitioned/<time>/share-K/`, and the run fails unless all shares pass
  and cover the exact unpartitioned test set.
- **Cleanup and filters:** on finish, timeout, or interrupt, remote process groups get
  SIGTERM then SIGKILL after 30 s, removing the directory and lock only once gone.
  Arguments after `--` pass through as nextest filters, `--reuse DIR` reuses a prior
  archive, and doctests still run through `mise run test`.

### Access-control matrix

`crates/sparkles-http/tests/router_tests/auth/acl_canary.rs` verifies that unauthorized
callers learn no hidden data from any HTTP route. Every `auth::ROUTES` entry requires a
row in `acl_canary/matrix.rs` (`every_route_is_classified` fails on missing rows), while
routes mounted by other crates are verified absent from `sparkles-http`.

Tests run requests anonymously and as cross-dataset, single-graph, and triple-protected
callers against two servers differing only in hidden data. Any leaked token or response
difference (catching hidden-data counts or estimates) fails the test, and administrator
requests must see the tokens so vacuous requests fail too. Explicitly public figures
(such as branch disk bytes) are declared per row.

### Conformance suites

`scripts/fetch-test-suites.sh DIR` fetches pinned shallow sparse checkouts (~50 MB total)
of all external suites and prints environment exports
(`export $(scripts/fetch-test-suites.sh .artifacts/test-suites)`).

- **W3C SPARQL and SHACL:** `crates/sparkles-core/tests/w3c.rs` reads `../../apache/jena`
  or `SPARKLES_W3C_DIR` (`SPARKLES_SHACL_TESTS` for SHACL), running each suite and cursor
  batch size in parallel (cutting full runtime from 433 s to 82 s and plain spill from
  156 s to 66 s on a 20-core gate host). All suites pass: SPARQL 482/482, 328/328,
  157/157, and 269/269; SHACL 98/98 and 20/20; 8 SHACL 1.2 list tests; and 32 SHACLC
  round-trip pairs (`w3c-known-failures.txt` is empty).
- **Reference evaluator oracle:** `reference_` tests in `w3c.rs`, `tests/integration/query_cursor.rs`,
  and `src/sparql` optimizer/filter tests compare against the literal algebra reference
  evaluator in `crates/sparkles-core/tests/support/reference` (`w3c-reference-known.txt`
  is empty). `check.rs` validates open columns by position, computed numbers by datatype
  and value, other terms exactly, and ordered slices against allowed sort orders.
  `with_spec_readings(true)` selects strict W3C readings over Jena differences;
  `SPARKLES_REFERENCE_KEEP_GOING=1` and `SPARKLES_REFERENCE_SKIPS=1` report all
  disagreements and skip reasons.
- **Property-based differential fuzzing:** `sparql_diff_proptest.rs` compares eager,
  3-batch-size cursor, and low-memory spill cursor modes against the reference evaluator
  on 1,000 fixed random cases (`PROPTEST_CASES=2000` scales runs), shrinking failures and
  matching empty-graph `FROM NAMED` semantics.
- **JSON-LD 1.1 (`mise run test:jsonld`):** runs W3C `json-ld-api` and `json-ld-framing`
  manifests offline against `sparkles_io::jsonld`, skipping 1.0-only, remote document, and
  HTML script manifests. Framing tests requesting the 1.0 mode run with its two different
  defaults, except those using the `@last` embed flag. A test listed in
  `jsonld-known-failures.txt` that passes is counted and reported rather than failing the
  suite. Runs that set `SPARKLES_JSONLD_SUITES` (as the task does) fail when a manifest is
  missing, and the task stops when the suites cannot be fetched. Not in the batch gate.
- **ShEx 2.2 (`mise run test:shex`):** reads `jena-shex` or `SPARKLES_SHEX_TESTS`. Passes
  425 syntax, 99 negative-syntax, 14 negative-structure, 418 representation, 418 ShExR,
  and 1,062 validation tests (1 listed in `known-failures.txt`; 42 blank-node label tests
  skipped).
- **W3C OWL 2 (`mise run test:owl` and `w3c_owl2_rl`):** reads pinned `all.rdf`
  (`SPARKLES_OWL2_TESTS`). `test:owl` checks 335 RDF/XML cases for strict DL reads,
  EL/QL/RL profile checks, and round-trips (`w3c_owl_known.txt` lists 31 OWL 1 / anonymous
  individual differences). `mbx test -p sparkles-reasoner --test w3c_owl2_rl` runs 70
  OWL 2 RL cases in both closure and direct-rule modes, pinning 97 of 102 passing verdicts
  (4 uncheckable conclusions, 1 reflexive inference outside OWL 2 RL).
- **openCypher TCK and Bolt drivers:** `mise run test:tck` runs read scenarios from
  `SPARKLES_TCK_DIR`, matching expected error types and phases (`tck-exclusions.txt`
  excuses only matching reasons and fails if excluded cases pass; `SPARKLES_TCK_SUGGEST=1`
  suggests new entries). `mise run test:bolt` runs pinned official Neo4j Python, Node.js,
  Go, and Java drivers (Bolt 5.4, 5.6, 5.8) via `scripts/bolt-drivers/run.py` against
  plain and TLS debug servers (`mise run bolt:fuzz` fuzzes codec and state machine).

### Fast parser comparison

`mbx test -p sparkles-io --test fast_parsers_proptest` feeds random N-Triples, N-Quads,
Turtle, TriG, and SPARQL JSON/TSV/XML documents (some with small defects) to both the fast
and reference parsers, failing on disagreement. RDF parsers also run across multiple
threads on small chunks, asserting that strict mode parses enough multi-piece documents to
exercise parallel chunking.

SPARQL RDF Thrift has no reference parser and tests via round-trip. Scale from the
default 256 cases with `PROPTEST_CASES` (for example, `PROPTEST_CASES=25600`); known
differences from `sparesults` are permitted only when independently verified or matched
on a repaired document.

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

`mise run test:jena-clients` (`scripts/test-jena-clients.sh`) builds a debug server on a
kernel-assigned loopback port with `--gsp-direct-naming` and runs
`testsuite/jena-clients/JenaClients.java`. It exercises Jena's `RDFConnectionRemote`,
`RDFConnectionFuseki`, `GSP`, `DSP`, `QueryExecHTTP`, and `UpdateExecHTTP` across send
modes, result formats, RDF syntaxes, gzip, uploads, direct naming, SHACL, text/binary RDF
Patch, and Fuseki admin routes. It prints a line per check and exits with the number of
failures, capped at 100. Set `JENA_HOME`, `JAVA`, `SPARKLES_BIN`, or `PORT` to override
defaults (not part of `mise run ci`).

`JenaClientsTest` in `mise run jvm:test` compiles the same Java 17 file against Fuseki
(comparing Jena's in-memory dataset with `sparkles:DatasetSparkles`) and an embedded
`RDFConnection.connect(dataset)`.

### Browser integration tests

`mise run ui:e2e` builds the formatter WebAssembly module, UI, and debug server, starts
two loopback `sparkles serve` instances (one authenticated, one unauthenticated allowing
private outbound addresses), and runs Playwright (`ui/tests/e2e`) in headless Chromium.
The Pattern pane, plan pattern, and **Apply to query** facets require the Wasm module
(checked in `SPARKLES_UI_DIR` or `ui/build`; `SPARKLES_E2E_NO_WASM=1` skips the precheck).
Use `nix develop -c mise run ui:e2e` for the pinned Chromium, `SPARKLES_BIN` to swap the
server binary, or `-- -g Pattern` for Playwright filters. The suite is not in
`mise run ci`. It runs in the [browser workflow](#browser-tests-in-ci) and as the Linux
flake `ui-e2e` check.

With `CI` set, the suite uses two workers and longer timeouts, retries a failed test once
and stops after 20 failures. A retry first deletes the datasets that the failed attempt
created, and the backup tests give each attempt its own repository, restored dataset and
policy. `SPARKLES_E2E_LOGS=DIR` writes the logs of both servers to `DIR`.

`mise run ui:e2e:mock` builds `ui:wasm` and runs `ui/tests/mock` sequentially (~11 min)
against the stateful mock server in `ui/mock` (not in `mise run ci`). Tests requiring a
clean dataset create their own because other tests mutate `foaf`.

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

`crates/sparkles-py` builds the `sparkles` Python package ([USAGE](USAGE.md#python),
[spec P01](specs/P01-python-bindings.md)) as a standalone Cargo workspace with its own
`Cargo.lock` so ordinary Rust builds need no Python or PyO3. Refresh its lockfile from the
root lock with `mise run py:lock` when shared library dependencies change.

- **Local test suite (`mise run py:test`):** builds the extension into the root `target`,
  stages the package in `target/py`, and runs pytest (`crates/sparkles-py/tests`),
  including mypy `stubtest` and upstream `rdflib` conformance tests
  (`crates/sparkles-py/tests/rdflib_upstream/`; `exclusions.py` fails if an excluded test
  starts passing). Pinned dependencies come from `requirements-test.txt`
  (`SPARKLES_PY_TEST_DEPS=required` fails when mypy or rdflib is missing; extra args pass
  through, as in `mise run py:test -- -k transaction`).
- **Oldest Python stubtest and lint:** `py:test` re-runs `test_stubtest` against the
  oldest `requires-python` interpreter via `uv` (`SPARKLES_PY_OLDEST=required` in the
  batch gate). `mise run py:lint` runs Clippy with default features and with none. Both
  run in `mise run ci`.
- **Source distributions and wheel checks:** `mise run py:sdist` (`scripts/py-sdist.py`)
  bundles vendored `[patch.crates-io]` crates into `target/wheels`. `mise run py:wheel-test -- <wheel or sdist> <python>...`
  validates installed packages in fresh virtual environments (`scripts/py-wheel-test.sh`).

#### Release workflow

`.github/workflows/python-wheels.yml` runs on `main` pushes and PRs touching the binding
or its crates (building the x86_64 manylinux dev wheel) and on manual dispatches. The
server release calls it for `v*` tags. Release builds produce an sdist
and abi3 wheels for manylinux 2.28, musllinux 1.2 and Windows on x64 and arm64, plus
Apple Silicon macOS. Each job tests installed wheels on CPython 3.10 and 3.14 (Alpine for musl;
wheel-from-sdist for sdist) before publishing
([Releases](#releases)). Reproduce x86_64 Linux wheels locally with Docker
(`quay.io/pypa/manylinux_2_28_x86_64` or `musllinux_1_2_x86_64`) using
`maturin build --compatibility manylinux_2_28` or `musllinux_1_2`.

### JVM bindings

`crates/sparkles-ffi` builds the native JVM library ([USAGE](USAGE.md#jvm-apache-jena),
[spec P04](specs/P04-jvm-bindings/README.md)) over UniFFI 0.32 alongside
`sparkles-ffi-bindgen` in one Cargo workspace (`mise run jvm:lock` syncs `Cargo.lock`).
The library also exports the hand-written C merge-gate ABI (`include/sparkles.h`,
`src/c_api.rs`; `SPARKLES_C_ABI_VERSION` bumps on breaking changes, verified against
strict C11 `examples/gate.c`).

- **Build and test tasks:** `mise run jvm:native` (`scripts/jvm-native.sh`) builds the
  release library into `target` and writes Kotlin bindings to `target/jvm/uniffi`.
  `jvm:build`, `jvm:test`, and `jvm:sample` run Gradle through `scripts/jvm-gradle.sh`
  under a shared checkout and target lease (`sparkles.nativeLib` and `sparkles.bindings`
  override paths). `jvm:test` runs Jena contract tests, spec examples, and jena-core's
  JUnit 3 graph suite; `jvm:sample` builds and runs the Java sample with `-Xlint:all -Werror`.
- **Dev profile stack sizing:** `JVM_PROFILE=dev` sets `-Xss4m` and
  `RUST_MIN_STACK=4194304` so HotSpot JNA callbacks stay on original thread stacks.
- **Direct JNI fast paths:** `crates/sparkles-ffi/src/jni_calls.rs` (`SparklesJni`)
  accelerates frequent small calls (`read`, `contains`, `count`, `find`, `query`, `write`)
  on UniFFI handles, toggled via `-Dsparkles.jni=false` or a comma-separated group list.
  `mise run jvm:test` runs both `test` (JNI with `-Xcheck:jni`, filtering JNA's own
  reports and failing on any non-JNA or critical-region defect) and `testUniffi` (UniFFI
  only), and `mise run bench:bindings --jvm-opts=-Dsparkles.jni=false` measures UniFFI
  calls alone.
- **Benchmarks and packaging:** `mise run bench:jena` (and `bench:jena-remote --executor
  boat:bx_ID`) compares Sparkles, TDB2, and Jena TIM in fresh A/B/B/A JVMs.
  `./gradlew :sparkles-jena:perfCheck -Pdata=DATA.nt -Pqueries=QUERIES.tsv` and
  `mbx run --release --example perf --manifest-path crates/sparkles-ffi/Cargo.toml --target-dir target -- DATA.nt QUERIES.tsv 10`
  time targeted TSV queries. Builds produce `sparkles-jena`,
  `sparkles-jena-natives`, `sparkles-jena-all` (Fuseki bundle), source/Dokka JARs, and
  SHA-256 checksums across Java 17/Jena 5.6 and Java 21/Jena 6.2 ([Releases](#releases)).

### JavaScript bindings

`crates/sparkles-node` has its own Cargo workspace and lockfile (`mise run node:lock`),
paired with the `js/` pnpm workspace (`@sparkles-db/common`, `@sparkles-db/engine`,
`@sparkles-db/client`) pinned to Node 24.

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

`scripts/node-native.sh` stages the host release addon in `js/engine/native`
(`NODE_PROFILE=dev` for debug; `SPARKLES_NODE_NATIVE` overrides the path). Tests cover
transactions, cancellation, streams, `@rdfjs/data-model` and `@rdfjs/dataset` suites
(via worker thread), `rdfjs-store.test.mjs`, packed-archive installation, remote client
OpenAPI types, and `@anomaly/tear` property tests (`*.property.test.mjs`, tunable via
`PBT_SEED`, `PBT_MAX_RUNS`, `PBT_REPLAY`, mostly running on `memory-addon.cjs`). See
[Releases](#releases) for npm publication.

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

`scripts/bench-indexed-report.py` summarizes finished campaigns by printing the median and
range for each metric under ordinary and grouped writers, their median ratio, and
adjacent-process ABBA ratios.

For serial and writer scenarios, the report also prints mean commit synchronization time
from server counters; for serial scenarios, it adds engine overhead (mean request latency
minus sync time) to separate engine changes from drive flush jitter. Pass/fail verdicts
come from the harness's `gate-summary.json`, alongside X09 section 17.9 serial and
four-writer adjacent-ratio checks.

## Batch gate

### Premerge checks

`mise run premerge` (`scripts/premerge.sh`) runs ten fast checks before the batch gate
(two in parallel by default; e.g., `mise run premerge --jobs 3 client-ts client-rust doc-paths`),
logging under `.artifacts/premerge/` and holding the managed-target lease until exit.

Premerge verifies TypeScript and Rust generated clients against `docs/openapi.json`,
Python/Node/JVM binding lockfiles, P06 parity deferred lists in
`crates/sparkles/bindings.toml`, Rust third-party license notices (`licenses:ui:check`
separately checks the built UI bundle), Nix pins (when installed), documentation checks,
and script tests. Pass `--fix` to regenerate clients, lockfiles, and notices in order
before checking.

### Remote gate execution and evidence

Before pushing, `scripts/gate/gate.sh <rev>` runs selected checks (`scripts/ci.sh --jobs 1`,
`test:w3c`, `test:shacl`, `test:shex`, and plain/encrypted spill matrices; see
[Checks a batch selects](#checks-a-batch-selects)) on build hosts instead of the local
workstation. Each run pushes `<rev>` to `~/gate/repo.git` and starts systemd user unit
`gate-<short8>` in `~/gate/wt-<short8>` under `~/gate/.lock` (shared with
`~/lanes/.heavy.lock`), capped at `min(24 GiB, RAM - 2 GiB)` with 2 GiB swap on SSH hosts
or 12 GiB (no swap) on Boat ([remote executors](REMOTE-EXECUTORS.md)). Passing runs
remove their worktree; failures keep sources and drop build directories.

- **Retained CI receipts:** before cleanup, the CI half copies task logs, summary, and
  (under its managed-target lease) nextest JUnit XML plus adjacent MBX metadata into
  `ci-receipts/junit/test/<profile>/junit.xml` with hashes in `junit/manifest.json`.
  `ci-receipts.exit` fails if any selected Rust task lacks verified fresh or traceable
  origin evidence (`gate.sh --full <rev>` forces fresh runs; custom run names must start
  with an alphanumeric, underscore, or hyphen).
- **Split CI and conformance halves:** `scripts/ci.sh` (~45 min) runs on the primary host
  (`GATE_PRIMARY` or first gate host) while conformance steps (~18 min) dispatch to the
  first idle helper host (`--helper H` forces a helper; `--helper none` disables split).
  `GATE_HELPER=none` turns the split off, `GATE_HELPER=<host>` always splits onto that
  host, and an unresolvable `GATE_HELPER` exercises the unreachable-host fallback. The
  coordinator merges both halves into one `steps.txt` and `gate.exit`, falling back to
  sequential execution on unreachable SSH helpers (explicit Boat helpers fail closed).

| Invocation | Effect |
|---|---|
| `gate.sh <rev>` | Pushes and starts the gate, waits, fetches merged results, and exits with the gate code. |
| `gate.sh --no-wait <rev>` | Pushes and starts the gate, then returns for bounded waits. |
| `gate.sh --status <rev>` | Prints each half's progress, steps, and last memory sample (`active` while running). |
| `gate.sh --fetch <rev>` | Copies and merges results into `.artifacts/gates/main-gate-<name>-<host>/`. |
| `gate.sh --hosts` | Prints lock state, gate units, free GiB, and disk-floor status for each host. |
| `gate.sh --host <host> <rev>` | Runs ci on the named host, with the conformance half on a free configured helper. |
| `gate.sh --host <host> --helper none <rev>` | Runs the whole gate on one host. |
| `gate.sh --base origin/main~3 <rev>` | Selects checks from changes since the merge base of `origin/main~3` and `<rev>` (default `GATE_BASE` or `origin/main`). |
| `gate.sh --host <host> --link-only <rev>` | Runs only the server artifact link check on the named host (requires podman). |
| `gate.sh --full <rev>` | Runs every check with `--force` and no selection, matching the nightly gate. |
| `gate.sh --cargo-jobs 6 <rev>` | Sets `CARGO_BUILD_JOBS=6` on every host of the run. |
| `gate.sh --auto <rev>` | Splits when two hosts are idle, otherwise picks an idle host with disk or shortest queue. |
| `gate.sh --jobs 2 --tag j2 <rev>` | Passes `--jobs 2` to `scripts/ci.sh` and tags the run `<short>-j2` (also used with `--status` and `--fetch`). |

### Host placement, setup, disk floors, and build jobs

- **Benchmark host isolation:** two identical Intel Core i5-13500 hosts are reserved for
  benchmark work. The reference benchmark host (`SPARKLES_BENCH_HOST`) runs no gates,
  builds, or tests and is always excluded and refused by `gate.sh`. A secondary Intel
  Core i5-13500 benchmark host accepts a gate only as an explicitly permitted quiet
  migration fallback when unreserved; prefer local build hosts (`GATE_HOSTS`, defaulting
  to the configured local build/gate host) and Boat overflow. Settings can live in
  `~/.config/sparkles/gate.env` (environment variables override).
- **Remote script versioning and setup:** `gate.sh` installs `gate-start.sh` and
  `gate-inner.sh` under `~/gate/bin/v-<hash>/` so running gates are never overwritten.
  `scripts/gate/setup-host.sh <host>` prepares `~/gate/suites`, `~/gate/conformance.env`,
  and `~/gate/py-venv` (copying suites from the primary gate host through the coordinator
  host) and verifies linger, `mbx`, and disk space.
- **Disk floors:** every gate enforces a 110 GiB floor (`GATE_NEED_CI_GB`,
  `GATE_NEED_CONF_GB`, `GATE_BOAT_MIN_FREE_GIB`), running `mbx gc` (SSH) or disk cleanup
  (Boat) under the heavy lock and exiting 4 (`disk-below-floor`) if still short.
  Scheduling without GC uses `GATE_MIN_FREE_GB` (40 GiB whole) and `GATE_MIN_FREE_HALF_GB`
  (20 GiB conformance half); `gate.sh --hosts` reports `room-for-*` or `*-after-gc`.
- **Compile concurrency:** `CARGO_BUILD_JOBS` scales as `(cap_GiB - 1) / 2` clamped to
  `2..=8` (5 jobs at Boat's 12 GiB cap, 6 at 13 GiB, 8 at 24 GiB), overridable via
  `--cargo-jobs`, `GATE_CARGO_JOBS_HOSTS` (`hostA=6 hostB=8`), or `GATE_CARGO_JOBS`.

### Reruns of failed tests

When a gate's `ci` step exits 1 with `CI failed: test`, `scripts/gate/remote/test_retry.py`
reruns each failed Rust test once, alone, before conformance starts, forgiving the CI step
only when every rerun passes.

- **Strict eligibility:** `ci.sh` must have finished cleanly (not killed or interrupted)
  with every other task passing, a fresh JUnit report matching nextest's failure and
  timeout totals, a clean worktree before and after reruns, and `1` to
  `GATE_RETRY_MAX_FAILURES` (default 8) failed tests.
- **Isolated reruns:** each test runs alone via `mbx nextest run --no-capture --retries 0`
  under the managed-target lease with fresh `TMPDIR` and emptied `target/tmp`
  (`GATE_RETRY_SECONDS` total, default 2,400 s; 900 s per test; SIGTERM/SIGKILL after
  20 s), requiring a passing JUnit report with zero crate recompilation, followed by
  package doctests.
- **Verdict and evidence:** full passage writes `ci.forgiven` (listing flaky tests) and
  marks `FLAKY` in `steps.txt`. `ci.exit` keeps the original status, and the gate verdict
  skips it only when `ci.forgiven` exists and `test-retry.exit` is `0`. `test-retry.txt`
  plus `test-retry/` keep full logs and JUnit reports. Recurring forgiven tests belong
  under [known flaky tests](#known-flaky-tests).

### Timing cohort

Wall-clock-sensitive tests belong to the `host-timing` group in `.config/nextest.toml`
and are excluded from batch and nightly gate CI (`SPARKLES_TEST_EXCLUDE_GROUP=host-timing`,
adding `!group(host-timing)` via `scripts/changed-crates.py`), while lane CI, GitHub CI,
and `mise run test` still execute them.

`mise run test:timing-cohort` runs the group serially after the gate on one dedicated
idle worker (`SPARKLES_TIMING_WORKER`, e.g., `boat:bx_ID`, defaulting to hostname).
`scripts/timing-cohort.py check` compares timings against qualified thresholds
(`SPARKLES_TIMING_THRESHOLDS` or `--thresholds`) and writes a fix-forward `regression.md`
row on failure without blocking push. Checking a run from another worker or build
configuration exits `2` and asks for a new qualification. Qualify thresholds from 3+
`origin/main` runs via `scripts/timing-cohort.py qualify RUN RUN RUN --out FILE`
(`max(slowest + 3 * spread, 1.5 * slowest)`), pinned in `run.json` to worker, Boxington
version, Cargo and compiler overrides (`CARGO_ENCODED_RUSTFLAGS`, `CARGO_PROFILE_*`),
manifest profiles, and config hashes (results under `.artifacts/timing-cohort/<time>-<commit>/`).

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

The run invokes `scripts/ci.sh` without `--force` using the selected tasks (adding
`--changed` for partial workspace selections) and marks omitted conformance steps as
skipped in `steps.txt`. Commits without `select-checks.py` or runs without a base run
every check.

When Rust packages are selected, the CI half runs W3C, SHACL, and ShEx suites directly,
so conformance steps add per-suite summaries and spill matrices. The coordinator runs the
same selector to decide whether to launch a conformance half; the nightly gate covers
cross-cutting effects omitted by batch selection.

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

The screen is skipped only when every changed file cannot affect the server's query path
or screen scripts:

- **Skipped paths:** documentation, GitHub workflows, deployment and Nix files, test-suite
  data, JavaScript and JVM packages, CI/gate/binding/license/release scripts and script
  tests, crate-level tests/benchmarks/examples/fuzz targets, in-`src` unit-test files, and
  the OWL, SHACL, SHACLC, ShEx, client, office-import, memory-import, browser-formatter,
  and binding crates.
- **Screen-triggering paths:** the query engine, the server and linked crates, any
  `Cargo.toml` or `build.rs`, `Cargo.lock`, toolchain files, `mise.toml`, `vendor/`,
  embedded UI and OpenAPI files, screen build/timing scripts, unmapped files, empty diffs,
  and `--full` runs.

### Nightly gate

`scripts/gate/nightly.sh` fetches `origin` and runs `gate.sh --full` on `origin/main`
when the commit differs from `last-pass` (`--install` adds a systemd user timer at
`GATE_NIGHTLY_AT`, default `*-*-* 02:30:00`; `--uninstall` and `--dry-run` manage it;
requires a fixed SSH `IdentityAgent` socket).

- **Serial vs. parallel script-test check:** full and nightly gates run
  `mise run test:bench-scripts:compare` (~13 min) after `ci`, failing if serial
  `unittest discover` and parallel runner verdicts or counts differ.
- **Logs and fix-forward:** logs live under `.artifacts/gates/nightly/` and results under
  `main-gate-<short>-nightly-<host>/`. Failures write `FAILED` with the failing range and
  merges to bisect (`scripts/ci.sh --force <task>` or `gate.sh --full --tag bisect-<n> <merge>`)
  and fix forward; update `scripts/gate/select-checks.py` if a batch rule missed it.
- **glibc 2.28 link check:** before the full gate, the nightly gate runs
  `scripts/server-artifact-link-check.sh` (~12 min) on `GATE_LINK_HOST` (or first host
  with rootless podman), building `sparkles-server` in the pinned manylinux 2.28 image
  and running `scripts/server-artifact.py audit` (`gate.sh --link-only --host H <rev>`).
- **GitHub workflow report and streaks:** `scripts/gate/github-runs.py` summarizes latest
  push and scheduled runs on `main` (warning without blocking; `GATE_GITHUB_RUNS=0` skips).
  Workflows with 2+ consecutive failures open one roadmap row draft under
  `.artifacts/gates/github-streaks/drafts/` until a green run closes the streak
  (`--no-streaks` disables).

## Continuous integration

The workflows in `.github/workflows` use GitHub's standard runners by default.
`Clippy (linux-amd64)` always runs on `ubuntu-24.04`. When a change selects
both Clippy and `Rust (linux-amd64)`, the jobs run in parallel. The Rust job
uses a [larger runner](#larger-runners) when one is configured.

The workflow in `.github/workflows/ci.yml` runs on pushes to `main`, tags matching
`v*`, merge groups, pull requests and manual dispatches. Tags, merge groups and manual runs select all Rust checks.

| Job | What it runs |
|---|---|
| Release tag | On a push to `main`, the workflow checks whether a [server release](#releases) covers the same commit. |
| Changes | The selector finds affected Rust checks and the trusted base for the API inventory. |
| Checks | The job checks formatting, scripts, documentation paths, licenses, API compatibility and generated clients. It builds the UI and tests the UI, website and Homebrew tap. |
| Rust | The job runs nextest, doctests, PKCS#11 handshakes and Jena clients. |
| Clippy | The job checks the workspace, the wasm32 formatter and each binding with and without default features. It also runs the WebAssembly tests. |
| CI result | The job rejects missing decisions, unexpected skips, cancellations and failures. |
| Features | The **compatibility-features** input selects six server configurations. |
| Other platforms | The **all-platforms** input adds Clippy, nextest and doctests on Linux arm64 and macOS arm64. |

On pull requests, `scripts/ci-select.py` compares the base and merge trees with
rename detection disabled. It uses reverse dependencies from `scripts/changed-crates.py`
to identify changes that reach libraries with doctests. Workspace sources select
workspace tests and Clippy. Binding source changes alone select Clippy. The UI JSON
fixtures and binding sources read by Rust tests also select the workspace tests.
Ordinary documentation, website, deployment or Nix changes alone skip both Linux Rust jobs.
Shared inputs, manifests, workflows, unknown paths and selection errors select
every check.

On `main`, a running workflow finishes while the newest push replaces any queued
push. `scripts/ci-main-base.py` looks back up to 20 completed pushes for a successful
ancestor that ran both Rust and Clippy. It looks past cancelled runs and prose
skips. A failed run or uncertain baseline selects all Rust checks. Only a cumulative
diff confined to Markdown under `docs/` or the root README, CONTRIBUTING, AGENTS
and CLAUDE files can skip both jobs. API documentation in `docs/API.md`, license
notices and the compatibility changelog always select both jobs.

Pushes to `main` and `v*` tags check the API inventory against the latest earlier
completed push to `main` that passed Changes and the inventory step, even if
Rust failed. `CI_MAIN_ACCEPTED_BASE` can supply a reviewed inventory baseline for
an initial run or a release update. A missing inventory baseline fails Checks.
CI result still verifies every job decision.

Each Linux Rust job runs `scripts/ci-rust.sh` under its own Boxington target lease.
In the test job, Cargo resolves features across the workspace. The first nextest
invocation excludes the timing group. The second runs only that group with one
test thread. The transcript import integration test reserves all test slots while
it sends 5 MiB through the server with its usual 30 second query deadline.

Each invocation moves its JUnit report outside the target before the next one
starts. The job uploads both reports as `junit-linux-amd64` for seven days and
lists retries in the summary. A failure leaves the remaining checks enabled and
the first failing status determines the script's exit code.
SoftHSM and Apache Jena exercise the local `target/debug/sparkles` binary.
If neither suite produced a report or the binary is missing, the job rebuilds
the CLI. A failed rebuild marks both client checks as blocked and preserves
the first failure status.

The job fetches the W3C SPARQL and RDF suites, Jena's SHACL and ShEx suites
and Oxigraph's JSON-LD documents through `scripts/fetch-test-suites.sh`. Raising
the pinned commits may require updates to the known-failure lists.

The memory sampler in `scripts/ci-memory.sh` reports memory, swap, load and the
largest compilers every 30 seconds. The test commands have a 160 minute limit
within the 180 minute job. Clippy has a 40 minute limit within its 45 minute job.
Both limits leave time for diagnostics and uploads.
On runners with less than 24 GiB of RAM, `scripts/ci-swap.sh` requests 2 GiB
of swap. It uses zram when the root filesystem is on device mapper and a swap
file elsewhere. The job removes its own swap on exit.

- **Platforms:** pushes run Linux x86_64 jobs while Windows storage tests run daily and
  on demand. Manual dispatches with **all-platforms** add Linux arm64 and macOS arm64
  Clippy and tests (macOS lowers core-dump limits to zero in test shells after running
  the unprepared native key-policy test).
- **Binding workflows:** `python-wheels.yml`, `node-packages.yml`, and `jvm-bindings.yml`
  run dev-profile Linux x86_64 checks on pushes/PRs touching each binding or its crates
  (excluding tests/benches/examples), plus the JVM compatibility matrix on PRs. The Node
  remote-client job reuses a cached `main` server binary across JavaScript and prose edits.
  On ordinary pushes and pull requests, Node and JVM Rust unit tests use the dev profile
  to reuse the native build's dependencies. Node passes the same host target triple to
  `napi` and the Rust tests so both use `target/<triple>/debug`. Tags and manual runs build
  release packages on all platforms. On macOS and Windows, Node builds and tests share
  `target/<triple>/release`. Linux builds the release addon in a separate container, so
  its host tests use the test profile, as do JVM Rust tests on all release platforms.
- The desktop workflow builds release bundles for Linux, Windows and macOS on every run.
  The macOS job tests the embedded runtime in the dev profile on branches and in the release
  profile on tags. Linux and Windows always test in the release profile.

Jena 6 removed the query builder's initial-binding API. Its compatibility run skips
that API's test, and the Jena 5 run keeps it. The remaining small-query tests run on both
versions. Substitution tests remain separate because their semantics differ.

`windows-storage.yml` runs the store, disk, catalog and backup library tests on
Windows x64 daily at 04:43 UTC and on manual `workflow_dispatch`. It excludes the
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
the workflow. The separate [server candidate workflow](#server-artifact-candidates)
builds Nix packages and images only on request. The [Nix](#nix) section describes
the build set.

#### Browser tests in CI

`.github/workflows/browser-e2e.yml` runs `ui/tests/e2e` in headless Chromium against real
`sparkles serve` processes on a GitHub-hosted runner.

| Event | When the suite runs |
|---|---|
| Pull request | The change reaches the UI, its browser tests, the formatter, the Cargo or mise configuration, the vendored crates or the HTTP, runtime, CLI or OpenAPI crates. |
| Push to `main` | The change includes a file outside the documentation, website, desktop, deployment, Nix, JavaScript and JVM paths, so engine changes run it too. A matching release tag replaces this run. |
| `v*` tag or manual dispatch | Always. |

The job caches the debug server and the formatter's browser module under a digest of their
inputs, so a change to the UI alone skips the Rust build. On a cache miss it restores the
dependency cache that the Node remote-client job saves. Chromium comes from the
`@playwright/test` pin, which matches the flake's `playwright-driver`.

A failed run uploads the Playwright report, the traces and both server logs as the
`browser-e2e-<attempt>` artifact for seven days. `pnpm exec playwright show-report DIR`
opens the downloaded report. A test that passes only on its retry is annotated as flaky on
the workflow run. The batch gate does not run the suite, and
`scripts/gate/github-runs.py` reports the workflow's latest result on `main`.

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

The image scan requires Docker or Podman and builds the `base` stage without layer cache
so every installed Debian package is inspected (tests verify later stages add no Debian
packages).

Because Debian can publish fixes on one architecture first, CI scans amd64 and arm64
natively (`--image-only`) and evaluates both inventories together (`--images`), failing
when Debian has fixed a CVE on either architecture. Local runs scan only the host
architecture and do not replace the release workflow.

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

The server release scans both image architectures alongside the candidate builds.
Publishing images requires a clean scan of the images and dependencies, and the same scan
covers the language packages. A `jvm-vX.Y.Z` retry tag runs its own Cargo and npm scan
with `--dependencies-only` alongside the JVM builds. A failed scan blocks publication.

The `owner` in `.github/advisory-exceptions.toml` (`[policy]`) triages failed scans by
updating dependencies across all affected lockfiles first.

When no fix exists or shipped code cannot reach the defect, add an `[[exception]]` entry
naming the advisory, package, and lockfiles (manifest for vendored crates; `Dockerfile`,
CVE ID, and Debian package for images) with owner, rationale, start date, and expiry (at
most 90 days). Expired, future-dated, or stale entries fail the scan; check policy
offline with `python3 scripts/advisories.py --check-policy`.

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

The repository variable `SPARKLES_RUNNER_LARGE` selects the Linux x86_64
runner for Rust tests in CI. `SPARKLES_RUNNER_ARM_LARGE` selects the Linux
arm64 runner for the optional `other-platforms` CI job.

On release tags, both variables also select the runners for the Linux server
candidates, desktop bundles and binding builds, including the Node client's
test server. The smaller JVM and Python packaging jobs use `SPARKLES_RUNNER`
in the same way. `SPARKLES_RUNNER_MACOS` selects the Apple Silicon runner for
the macOS server candidate, desktop bundle, Python wheel, Node addon and JVM
native library. Published releases follow the same rule.

Pull requests, pushes to `main` and scheduled runs of these workflows use
`ubuntu-24.04`, `ubuntu-24.04-arm` and `macos-15`. A manual run does too, unless
**use_namespace_runners** selects the configured runners. The **github-hosted**
input takes precedence over every other setting. A manual run of `release.yml`
sets it for the server candidates, which then build on GitHub's Linux, macOS and
Windows runners.

The server's production UI always builds on `ubuntu-24.04`. Jobs that collect,
attest or publish artifacts also run only on GitHub's runners, as do all jobs
that request an OIDC token or receive a publishing secret.

The following steps configure
[Namespace for GitHub Actions](https://namespace.so/docs/solutions/github-actions).

1. In the [repository settings](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/enabling-features-for-your-repository/managing-github-actions-settings-for-a-repository) under **Actions** and **General**, find
   **Approval for running fork pull request workflows from contributors**.
   Choose **Require approval for all external contributors** and save the change.
   Review workflow changes before approving a fork run.
2. Connect the repository to the Namespace GitHub App. In
   [Runner Profiles](https://cloud.namespace.so/workspace/actions/profiles),
   create a profile named `sparkles-ci` for Ubuntu 24.04 on AMD64 with
   16 vCPUs and 32 GB of memory, and optionally a matching Ubuntu 24.04 ARM64
   profile named `sparkles-ci-arm` for `SPARKLES_RUNNER_ARM_LARGE`.
3. Enable an NVMe [Cache Volume](https://namespace.so/docs/solutions/github-actions/caching)
   on each profile. The deployed AMD64 profile `sparkles-ci` has a 100 GB volume, and
   the ARM64 profile `sparkles-ci-arm` has a 60 GB volume.
   [Volume budget](#volume-budget) describes how the builds stay below these sizes.
   Keep the default repository isolation. In **Show Advanced features**,
   restrict cache updates to `main`. Other branches can read a warm volume and
   change their local copy without saving those changes. In the profile's
   caching settings, enable [Git repository checkouts](https://namespace.so/docs/solutions/github-actions/caching/git-checkouts)
   to attach the repository's Git mirror.
4. In GitHub **Settings**, open **Secrets and variables**, **Actions**, then
   **Variables**. Set `SPARKLES_RUNNER_LARGE` to `namespace-profile-sparkles-ci`
   and set `SPARKLES_RUNNER_ARM_LARGE` to `namespace-profile-sparkles-ci-arm` when
   ARM64 Namespace runners are enabled. Each profile supplies both the machine size
   and the volume. Leave `SPARKLES_RUNNER` unset to keep the smaller binding
   jobs on GitHub. [macOS release builds](#macos-release-builds) describes the
   profile for `SPARKLES_RUNNER_MACOS`.
5. Dispatch **CI** on `main` and check that **Configure Namespace Rust cache**
   reports a mounted volume. Check that `nscloud-checkout-action` ran.
   A second run can reuse the mirror, toolchain and nextest.
   Check **github-hosted** on a manual run to exercise the fallback.

Removing `SPARKLES_RUNNER_LARGE` restores `ubuntu-24.04`, removing
`SPARKLES_RUNNER_ARM_LARGE` restores `ubuntu-24.04-arm`, and removing
`SPARKLES_RUNNER_MACOS` restores `macos-15`. Fork pull requests
use GitHub runners even after approval. Merge groups run the Linux Rust CI jobs
on GitHub because their events omit the head repositories of individual pull
requests.

`SPARKLES_RUNNER_WINDOWS` selects the Windows x64 runner for storage tests,
desktop bundles, Python wheels, Node addons, JVM natives and server candidate
builds and validation. The default is `windows-2025`. Binding and desktop tags
and published desktop releases use the configured label. Fork pull requests
and dispatches with **github-hosted** use the default. Server candidates on
release tags use the configured label too. The archive's attested build record
names that label, and the installed release check reads it from there, so
changing the variable later does not affect published releases. Windows ARM64
stays on `windows-11-arm`. Changes, Checks, the optional feature matrix, macOS
tests, CI result, cache pruning, collection and publishing all use GitHub runners.

The builders use [Namespace checkout](https://namespace.so/docs/actions/nscloud-checkout-action)
only when the profile provides a Git mirror directory. Otherwise they use
`actions/checkout`. The manylinux job containers receive `/gitmirror` and
`NSC_GIT_MIRROR`. Builders that launch Docker after checkout copy the Git
objects into the checkout so Git also works inside those containers.

All jobs use GitHub's artifact actions so the GitHub UI, installed tests,
collection jobs and release workflow can read the same files.
[Namespace uploads](https://github.com/namespace-actions/upload-artifact)
go to separate storage. Downloading them on GitHub runners would require
the [Namespace download action](https://github.com/namespace-actions/download-artifact)
and [OIDC federation](https://namespace.so/docs/federation/github-actions)
with `id-token: write`.

The large GNU server builder allows 30 GiB of RAM and up to 4 GiB of swap in
its container. Cargo uses the available CPUs. The default GitHub runner limits the
container to four CPUs and 14 GiB of RAM and runs one Cargo job for ThinLTO.
The server and desktop jobs turn `CARGO_BUILD_JOBS=default` into the CPU count
before they build, because Boxington 2.5.1 runs Cargo without its cache when
the variable holds `default`.
The job logs its cgroup limits, memory peak and events around the build.
The macOS server archive and Desktop builds each use four Cargo jobs on a Namespace
profile and two on `macos-15` to limit concurrent compiler memory use. The Windows
Desktop build uses four jobs, and Boxington delays compilers that would not fit in
memory. The Windows server archive keeps one job for the build with PDB debug information.

### macOS release builds

The Namespace profile for `SPARKLES_RUNNER_MACOS` needs an ARM64 macOS image, a
cache volume and cache updates from `main` and `v*`. Namespace matches release
tags against the same list as branches. The deployed profile `sparkles-ci-macos`
has a 60 GB volume. Set the variable to `namespace-profile-sparkles-ci-macos`.

After checkout, `scripts/ci-macos-volume.sh` puts rustup's commands ahead of the
image's Homebrew Rust, which ignores `rust-toolchain.toml`. It then takes the
mount path from `NSC_CACHE_PATH`, which defaults to `/Volumes/cache`. It checks
that the path is a mounted volume and gives each build its own
`sparkles-macos-v1-*` directory there. The directory holds Cargo downloads, Rustup
toolchains, Boxington objects, the pnpm store and the Gradle, pip and uv caches.
Each build sets the tools' own variables to these paths and limits its Boxington
directory to its share of the [volume budget](#volume-budget). When no volume is
mounted the build starts cold. On `macos-15`, the Node, JVM and pnpm steps use
GitHub's cache as before.

Every macOS build sets `MACOSX_DEPLOYMENT_TARGET` to 11.0, so a runner with a newer
SDK still produces binaries for macOS 11 and later. Tauri replaces that variable
with `bundle.macOS.minimumSystemVersion` from its configuration, which holds the
same version.

The server archive's attested build record names the macOS runner label, as it does
for Windows. The installed release check verifies the attestation, reads the label
from the archive and then runs the archive on `macos-15`. Changing
`SPARKLES_RUNNER_MACOS` later does not affect published releases.

### Caches

A Linux profile mounts its volume at `/cache`. When `NSC_CACHE_PATH` names a mounted
volume, [Namespace's cache action](https://namespace.so/docs/actions/nscloud-cache-action)
stores the versioned Apache Jena distribution, Gradle caches, pnpm store and
host pip cache there. Without a volume the jobs keep their usual GitHub cache
settings. The mirror and the build cache work independently.

The action's Rust preset covers Cargo dependencies and build outputs.
Sparkles also needs separate Rustup and Boxington directories and fixed
bind mounts for the container builds. Before Rust setup,
`scripts/ci-rust-volume.sh` places Cargo downloads, Rustup toolchains and
Boxington objects in separate directories for each build. The script accepts
only the canonical mount at `/cache` and skips symlinked cache directories.
The Linux CI job uses the following paths.

| Setting | Volume path |
|---|---|
| `CARGO_HOME` | `/cache/sparkles-v2-ci/cargo` |
| `RUSTUP_HOME` | `/cache/sparkles-v2-ci/rustup` |
| `MBX_CACHE_DIR` | `/cache/sparkles-v2-ci/mbx` |
| Checkout `target/` | `/cache/sparkles-v2-ci/target` |
| Pinned nextest | `/cache/sparkles-v2-ci/nextest/` followed by the version |

After checkout, the job bind-mounts the cached target at its normal path (desktop builds
also bind `desktop/src-tauri/target` to `/cache/sparkles-v2-desktop/desktop-target` and clear
old `release/bundle` outputs).

The `sparkles-v2-*` directories start cold. Cleanup leaves the older directories
intact because older revisions can use them without registering. Reclaim that
space only when the volume is offline and no older job can still use it.

Linux Rust CI reports volume usage before and after the build. At setup it removes
plain build outputs, downloads and toolchains from other Rust jobs whose caches
have been idle for seven days. Each job refreshes its cache directory before use.

The last CI job using the volume drops debug incremental data if the plain target
exceeds 24 GiB. If the target still exceeds that limit, CI clears its contents.
CI also clears the Cargo registry and Git caches individually when either exceeds
4 GiB. These limits govern what CI retains between runs. Builds can use more space
while they run.

All jobs on one profile share its volume. Each job starts from a private copy of
the last saved volume, and the last job to finish replaces that volume for
everyone. Parallel builds therefore do not combine their caches, and one release
run can leave most builds cold for the next. A volume above the profile's
configured size is not reused, and the next job starts with an empty one.

A profile that saves volumes only from `main` does not save them from release
tags. To warm a build before a release, dispatch its workflow on `main` with
**use_namespace_runners**. The **Configure Namespace Rust cache** step prints the
volume usage at the start of each job, which shows whether the volume was warm.

Container builders pass the volume in with isolated targets per binding, image, and
toolchain: GNU Node and JVM builders mount `/build/target` and extract source archives
without commit timestamps so backwards source moves trigger rebuilds, Alpine Node and
Python wheel builders mount per-platform `target/` directories, and clean runtime
containers receive only the candidate binary. Python wheel builders also mount `/cache`
itself and keep Cargo downloads, the container's toolchain and Boxington objects under
`/cache/sparkles-v2-python-*/wheel`.

Namespace runs skip both Rust cache transfers to GitHub. An empty volume
starts a cold build. GitHub-hosted Rust CI uses `Swatinem/rust-cache` for
the registry and dependency outputs and `actions/cache` for the Boxington
store. Only runs on `main` save these entries. Clippy always runs on a hosted
runner and saves its own caches even when the Rust job runs on a larger
runner and saves nothing to GitHub. The feature matrix restores the
Rust job's cache without saving. Manual platform builds use their own keys.

The CI jobs use Boxington 2.5.1 in local mode with the link cache off.
The Linux Rust job keeps a plain target directory and runs build scripts
directly so GitHub's cache cleanup can remove workspace binaries safely.
It disables development LTO and trims the object store to 6 GiB on
successful runs on `main`. The Clippy job has the same limit. Each
workflow's pruning job uses `scripts/gha-cache-prune.py` to keep the newest
GitHub entry in each family.

The Windows Desktop build on a GitHub runner keeps its Boxington objects in GitHub's
cache through the action's `github` backend. Release tags can restore only entries that
`main` saved, and the Desktop workflow does not run on pushes to `main`. To warm the
build before a release, dispatch the workflow on `main` at the commit to be tagged. The
action saves the objects only when the whole job succeeds. A version change recompiles
every Sparkles crate, so an entry from an older version supplies only the third-party
crates. GitHub deletes an entry that no run has read for seven days, and may evict it
earlier when the repository reaches its cache limit. The daily Windows storage workflow
deletes superseded entries. The other Windows release builds start cold.

On GitHub, JVM and Node development builds cache binding dependencies
and Boxington objects by platform and profile. Linux wheels cache the
object store. Linux release containers reuse Cargo downloads, and JVM
and Node builders retain up to 512 MiB of Boxington objects each there. The
Alpine addon also retains Rustup and pnpm downloads. Maturin and napi
use the Boxington shim for child Cargo commands.

The Linux wheel, JVM and Node build containers install the pinned Boxington
version from checksum-verified portable binaries. They use a separate compiler
shim directory and turn the link cache off. Cache files return to the runner's
ownership before a save.

Local builds use Boxington's default learned incremental reuse and managed targets.
CI uses Boxington's CI defaults, which disable learned and Cargo incremental reuse
unless eager reuse is explicitly selected. No eager policy is forced for disposable
runners. Production profiles, compiler optimization and linker selection stay unchanged.

Mise tasks consuming compiled binaries wrap downstream commands in `sparkles-task` to
hold the managed-target lease across the full run (benchmarks, binding tests, browser
tests), rebuilding what they consume inside that lease. `scripts/ci.sh` holds one lease
for the whole run, preventing mid-run collection.

Regression tests verify target collection with and without leases across single tasks and
CI steps. Mise task keys include effective non-secret Boxington build policy so linker or
incremental changes re-trigger checks; retain raw benchmark evidence in its immutable
record before temporary build outputs are collected.

Gradle and pnpm retain their existing caches. Hermetic Nix builds retain their
Crane dependency artifacts and Nix binary caches. The dev profile keeps line tables for
workspace crates and disables dependency debug information.

#### Volume budget

Boxington limits one store at a time, and a volume holds a store for each build.
`scripts/ci-volume-budget.sh` therefore keeps the total at or below 80% of the volume's
capacity. It measures everything on the volume and gives the current build's Boxington
directory what the other files leave, up to 40 GiB. Seven eighths of that may hold
objects. A build that has less than 12 GiB of targets, toolchains and downloads
also gets room for the difference.

When less than 16 GiB would remain for the store, the script removes the entire cache
directories of other builds, starting with the build that ran longest ago. Each job
has a private copy of the volume, so no running job can lose its files. Release caches
of an earlier builder image go first. If that is not enough, the build starts without
its own old targets, toolchains and downloads. Directories outside `sparkles-v2-*` and
`sparkles-macos-v1-*` count towards the total and are never removed, so an older
generation can leave a small store. The job log names every directory that was removed
and warns when the total stays above the budget.

The volume scripts set the limits before the build, because Boxington also collects
during a build and would otherwise apply the smaller limits that fit GitHub's cache.
The **Collect the Namespace mbx cache** step measures the volume again after the build
and collects to the new limits. Container builders collect their own stores, and the
release action then checks the total. When the total is still above the budget and no
older cache is left to remove, the action collects the container's store again to what
the other files leave.

The script uses 100 GB as the capacity on Linux AMD64 and 60 GB on Linux ARM64 and
macOS, or the size of the file system when that is smaller. Update these values in the
script when a profile's volume changes. `CI_VOLUME_CAPACITY_BYTES` replaces them for a
test.

## Releases

Prepare the release notes under `## Unreleased` in `CHANGELOG.md`. Include
`### Format` and `### Compatibility`, even when neither changed. Replace
`X.Y.Z` below with a stable version or a release candidate such as `X.Y.Z-rc.1`.
The [version tool](../scripts/bump-version.py) requires Python 3.11 or later.

```sh
scripts/bump-version.py --dry-run X.Y.Z
scripts/bump-version.py X.Y.Z
scripts/bump-version.py --check --tag vX.Y.Z
deploy/kustomize/generate.sh --check
```

The tool checks the current versions before writing any files. It updates
local Cargo packages in the five release lockfiles, binding manifests, desktop
metadata, chart and Kustomize manifests, website and installation examples.
Python takes its version from Cargo. The desktop package and Tauri configuration
keep the numeric part for Windows installers. Published macOS bundles use the
full tag version. The tool moves the Unreleased notes into a dated entry and
updates the targets and changelog references in `docs/api-breaks.toml`. Review
each compatibility entry against its original baseline. Fill in any empty
sections the tool added before checking the tag.

`scripts/bump-version.py --check` checks for drift without writing files.
The [release guard](../.github/workflows/release-guard.yml) runs this check on
pull requests and pushes that change release inputs. A tag push also checks
ancestry on `main`, agreement with the tag and nonempty release notes. A manual
guard or [release](../.github/workflows/release.yml) run accepts an expected
tag to check against the selected revision. The input neither creates a tag nor
changes the revision. A manual server release defaults to a dry run. Clearing
`dry-run` on `main` allows it to publish only commit-tagged test images.

Commit the reviewed changes and sign the tag locally with the configured SSH key.

```sh
git tag -s vX.Y.Z -m 'Sparkles X.Y.Z'
```

Push the release commit and its tag together so that both refs are visible when
the workflows start. Replace `vX.Y.Z` with the local release tag.

```sh
git push --atomic origin HEAD:refs/heads/main refs/tags/vX.Y.Z
```

A `vX.Y.Z` or `vX.Y.Z-rc.N` tag starts full CI, binding builds and the server
release. The release checks that the commit belongs to `main` before it builds
server candidates and scans advisories. The corresponding `main` workflows skip
duplicate work only when the release for that tag and commit has succeeded or
is running with a successful preflight.

The Server release workflow calls the Desktop, Python wheels, Node packages and JVM
bindings workflows, so one run builds and tests every candidate for the tag. Each
called workflow also keeps its own pull request and manual runs, and the language
packages keep their `main` runs.

| Stage of the tag run | Jobs |
|---|---|
| Check the tag and its commit | `preflight` |
| Build and test the candidates | `advisories`, `candidates`, `desktop`, `python-wheels`, `node-packages`, `jvm-bindings` |
| Publish the images and test the chart with them in kind | `images`, `chart` |
| Confirm every candidate, the advisory scan and the chart check | `release-ready` |
| Upload to PyPI and npm and stage the Maven deployments | `pypi`, `npm`, `maven` |
| Install the public packages | `pypi-installed`, `npm-installed` |
| Create the draft | `draft` |

No registry upload starts before `release-ready` has succeeded. That job requires every
build, the advisory scan and the chart check, which is skipped only when `SERVER_PUBLISH`
is off. The called workflows build, test and attest the candidates. The `pypi`, `npm` and
`maven` jobs then verify those attestations and upload the candidates of the same run
without rebuilding. They are defined in `release.yml` itself, because PyPI matches a
trusted publisher against the file that defines the job. A publisher whose repository
variable is off is skipped. The draft waits for the other publishers and for the
installation checks of the PyPI and npm packages.

If a build or an upload fails, rerun the failed jobs of Server release. A maintainer still
publishes the draft.
Publication starts the Desktop workflow again to attach the installers and the signed
update manifest.

A tag pushed before `main` can fail the ancestry check. The `main` builds run as
usual if the release failed, has not passed preflight or cannot be verified.
The lookup retries once after 20 seconds if the release is queued or preflight
is pending. Even an atomic push can start duplicate builds if preflight takes
longer. Nix still warms the cache on matching pushes to `main`.

### Language packages

A `vX.Y.Z` tag builds the Python, JVM and Node.js packages in the server release run.
A manual run builds and tests candidates without publishing.
Publication requires a tag push on the history of `main`, matching workspace,
chart and package versions, and one changelog entry with Format and Compatibility
sections. Rerun failed jobs to retry a registry, so that the original tested archives
are uploaded. A `jvm-vX.Y.Z` tag at the same commit as the canonical tag can also retry
Maven Central from `jvm-bindings.yml`. PyPI and npm have no retry tag, because their
trusted publishers accept only `release.yml`.

Each registry has a separate GitHub environment and publication queue.
One publication runs at a time per registry and up to 100 can wait in its queue.
Restrict its deployment tags and configure required reviewers before enabling the
corresponding repository variable.
The publish job starts only after a clean [advisory scan](#dependency-advisories) of the
tagged commit. Each binding workflow creates GitHub attestations tied to the source commit
and its own file, and retains the SHA-256 manifest and Sigstore bundle. The publish job
verifies the manifest and attestations, then checks the whole registry version before
writing. Matching files are skipped and a conflict stops the release. A rebuilt archive
with different bytes needs investigation.

For PyPI, configure a pending trusted publisher for `sparkles-db` with
`release.yml` and the `pypi` environment. Set `PYPI_PUBLISH=true`.
The workflow uploads the missing abi3 wheels and source distribution with
trusted publishing and PEP 740 attestations.

For npm, reserve the `sparkles-db` organization and set `NPM_PUBLISH=true`.
Bootstrap new packages with a narrowly scoped `NPM_TOKEN` in the `npm`
environment. Configure `release.yml` and that environment as trusted
publisher for all ten packages, then remove the token. The seven native
packages precede the engine. The publisher checks SHA-512 integrity and
requests provenance for each upload. A backfill uses a version-specific tag
when `latest` already points to a newer release.

For Maven Central, verify the `io.github.kclejeune` namespace and set
`MAVEN_PUBLISH=true`. Store the Portal token in `MAVEN_USERNAME` and
`MAVEN_PASSWORD` in the `maven` environment. Publish the signing key's public
part and set `MAVEN_SIGNING_KEY` to the armored private key and
`MAVEN_SIGNING_PASSWORD` to its passphrase. Java 17 and 21 run the staged
Fuseki bundle before the publisher signs the SDK, native libraries, classifiers,
bundle and metadata.

The staging step lists the planned Central deployments without signing or
uploading. Each artifact version stays together with its classifiers and
metadata. The publisher reserves 8 KiB per file for signatures, checksums and
ZIP headers and checks that every completed ZIP is below 900,000,000 bytes
before uploading any of them. This leaves room below the
[Portal upload limit](https://central.sonatype.org/publish/publish-portal-upload/).
Each ZIP creates a separate [user-managed deployment](https://central.sonatype.org/publish/publish-portal-api/).
The GitHub Actions summary lists each planned deployment, its ID and its last
known validation status, even if staging fails. An `unconfirmed` ID means
the publisher could not verify an ID for that part.
Wait for all deployments to validate, check their contents and release each
one in the Portal. A partial public release blocks another upload.

A retry within the same run reads the deployment IDs from `deployment.txt`,
one per line. A separate `jvm-vX.Y.Z` run, a missing receipt or an uncertain
upload requires a Portal check. This includes a rerun whose first attempt failed before
the `maven` job started. An empty `MAVEN_DEPLOYMENT_ID` uses the
receipts. To replace them, set this variable in the `maven` environment to
all surviving deployment IDs separated by commas. Each deployment name must
match the version, manifest digest and part number when the release spans
several ZIPs.

If a deployment failed validation, drop it in the Portal and check every
part, including uploads without a recorded ID. If no deployments remain,
set `MAVEN_DEPLOYMENT_ID=none` to ignore the dropped IDs. This override
always requires `MAVEN_CONFIRMED_ABSENT`.

Only after confirming that every missing part is absent in the Portal, set
`MAVEN_CONFIRMED_ABSENT` to the run ID and upcoming attempt number separated
by a slash, for example `123456/2` for the first rerun. The publisher uploads
only the missing parts. Set the variables before approving or rerunning the
job and clear them after use. A later attempt needs its own confirmation.

`package-smoke.yml` checks public packages weekly, on demand, and immediately after PyPI
and npm publishes or GitHub releases (Maven Central requires Portal release first, then a
manual smoke run; staged JVM checks need the local manifest).

Public checks verify GitHub attestations against the release commit and workflow without
a GitHub token, match npm tarball integrity hashes (including the native addon), and
run SELECT and ASK over ten inserted triples on Apple Silicon macOS and on x64 and
arm64 builds of Linux and Windows. Python and Node.js also run on Alpine Linux with
musl. Hosted publication and installation evidence remains outstanding.

### Server artifact candidates

`server-artifacts.yml` builds unpublished candidates on demand, daily, and on packaging
changes (engine, UI, and lockfile changes wait for the daily run; new `main` pushes
cancel superseded candidates while tag and manual runs isolate concurrency).

Pushes to `main` build only the x86_64 GNU Linux archive and run its install and container
checks. Pull requests, daily runs, release tags and manual runs build every target, validate
Windows and collect the distributions.

- A manylinux x86_64 job builds the UI and formatter Wasm once and verifies a clean checkout.
  A full run uses six parallel builders for GNU and static musl on x86_64 and arm64 Linux,
  Apple Silicon macOS and Windows x64. They verify asset digests and package the shared UI,
  generated docs and split debug symbols.
- **Validation and collection:** Linux install and container checks start as each archive
  finishes (exercising SELECT, ASK, persistent reopen, health checks, OCR PDF ingestion,
  and both Debian 13 and Debian 12 bases; only Debian 13 images upload), while Windows
  validation runs beside packaging. The collector rejects missing targets, wrong
  architectures, mismatched commits or lockfiles, and bad checksums. Release preflight
  starts advisory scans and candidate builds together; both must pass before publication.

Release tags build the Docker images on remote builders when
`SPARKLES_RUNNER_LARGE` names a [Namespace profile](#larger-runners). Manual runs
of the server candidate workflow do the same with **use_namespace_runners**. In the Namespace dashboard, open
[Federation](https://cloud.namespace.so/workspace/settings/federation).
Under **Associated GitHub organizations**, choose **Connect Organization**,
select the GitHub owner and grant the app access to this repository.
If the app is already connected, verify that the repository is included.
[GitHub OIDC federation](https://namespace.so/docs/federation/github-actions)
supplies short-lived credentials without a repository secret.

The image jobs run on GitHub's standard Ubuntu runners, one per native
architecture. Only the remote builder jobs request `id-token: write` in
the candidate workflow. The pinned `namespacelabs/nscloud-setup` action
authenticates the job. The pinned
[`namespacelabs/nscloud-setup-buildx-action`](https://namespace.so/docs/reference/github-actions/nscloud-setup-buildx-action)
connects Buildx to the Namespace Remote Builders. Each build selects its
Linux platform explicitly. Skopeo imports the Debian 13 OCI archive into
the local Docker daemon before `scripts/server_image.py` tests it.
Buildx loads the Debian 12 image directly for the same checks.

All other runs, including dispatches with **github-hosted** checked, use local
Buildx. These jobs have read access to repository contents
and use no Namespace credentials.

On a manual dispatch, **nix-image** adds the Nix binaries and both Nix
image variants for each Linux architecture. The job verifies versions and
runs the same image checks. Its artifacts stay separate from the Docker
archives used for publication.

The candidate build runs Boxington in local mode. GitHub-hosted Linux builds
cache crate downloads. The ARM musl builder also retains up to 2 GiB of
Boxington objects under the cache key for its image and toolchain. The
[Namespace volume](#caches) holds separate GNU and musl toolchains and
Boxington stores. Windows jobs keep compilation outputs in the checkout
and limit the temporary Boxington object cache to 2 GiB.

The outer `server:artifact` task activates the same pinned wasm-bindgen CLI as
`ui:wasm`, so the packer can record its version after the formatter task exits. A
regression keeps both task pins equal to the wasm-bindgen version in Cargo.lock.

The nightly gate builds the release binary in the same builder image and runs the same
ELF audit, as [the nightly gate section](#nightly-gate) describes.

The image digests in `scripts/server-artifact-images.json` identify the builder and
clean runtimes. Update a digest only after reading its official registry metadata and
repeating baseline and installed acceptance. A GNU candidate must use only baseline system
libraries, have no runtime search path, and require no GLIBC newer than 2.28 (a Nix
binary or a binary built on a newer Linux workstation does not establish that baseline).
Default OCR and embedding features stay enabled, while model execution requires separate
configuration outside the installed query smoke.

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
  .artifacts/server-candidate/sparkles-0.1.1-rc.3-x86_64-unknown-linux-gnu.tar.gz \
  .artifacts/server-candidate/SHA256SUMS 0.1.1-rc.3 rocky8 .artifacts/server-smoke-rocky8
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
before the builds. The [advisory scan](#dependency-advisories) runs alongside the
candidate builds and must pass before the workflow publishes images.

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
gh attestation verify sparkles-0.1.1-rc.3-x86_64-unknown-linux-gnu.tar.gz --repo kclejeune/sparkles
gh attestation verify oci://ghcr.io/kclejeune/sparkles:0.1.1-rc.3 --repo kclejeune/sparkles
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
when `Cargo.lock` does. Its data notices hold the terms of the EPSG definitions and the MIT
license of the bundled `models.dev` catalog, which the script reads from
`crates/sparkles-runtime/src/models/catalog/LICENSE-models.dev`. Ship it with binaries. The
Nix packages install it as `share/doc/sparkles/THIRD_PARTY_LICENSES.md`.

The script also writes `crates/sparkles-py/THIRD_PARTY_LICENSES.md` for the Python wheel
from that crate's own lock. It lists the crates the extension module links, which are the
engine's and PyO3's. maturin puts it in the wheel's `licenses/` directory with the
project's `LICENSE`, as `pyproject.toml` declares. It writes
`jvm/sparkles-jena/THIRD_PARTY_LICENSES.md` for the JVM library from the lock of
`crates/sparkles-ffi`, and the jar carries it in `META-INF` with the project's `LICENSE`.
Crates that state MPL-2.0 without a license file, such as UniFFI's, get the MPL-2.0 text
that another crate ships. It also writes `js/engine/THIRD_PARTY_LICENSES.md` from the
Node addon's own lockfile and `THIRD_PARTY_LICENSES-DESKTOP.md` from the lock of
`desktop/src-tauri`. The desktop application links `sparkles-runtime` as well, so its file
carries the catalog's license too. `licenses:check` checks all five Rust notices files.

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

- **HTTP and SPARQL:** follows `docs/openapi.json` (paths, methods, parameters, request
  and response members, status codes, represented error codes), excluding error prose,
  private UI routes, and baseline `x-sparkles-experimental` members (adding that marker
  later does not drop protection). SPARQL and Fuseki semantics follow Jena conformance,
  with deliberate differences tracked in [COMPARISON.md](COMPARISON.md).
- **CLI:** covers visible command names, aliases, flags, exit codes, and explicit machine
  outputs (`--format json`, `--results`), excluding human prose. Flags added `hidden: true`
  make no promise; visible flags later hidden keep their parsing contract.
- **Libraries, MCP, and metrics:** covers `sparkles` and `sparkles-client` (including
  re-exported core items), Python `_sparkles.pyi` / `_errors.py` / query-builder / rdflib
  exports, Node `@sparkles-db/{common,engine,client}` roots, JVM public APIs outside
  `internal` (native libraries and JARs still require exact version pairing), MCP tool
  names and schemas, and Prometheus metric names and label keys.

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

`docs/api-compatibility.toml` pins the explicit baseline source, feature profile, package
version, files, and SHA-256 digests. The initial bootstrap names an unreleased commit
(`info.version` `0.0.0`, not a published `0.1.0` API), and CI verifies baseline
immutability on an intact ancestor chain without fetching missing Git objects.

The second development baseline (`513dc1c37706`) protects post-bootstrap additions by
reading its HTTP spec, Rust facade exports, parity mappings, binding names/sources,
compressed CLI capture, and parser supplement directly from Git. Rust tests compare the
live command tree against both captures, and exceptions against the older baseline cannot
waive changes against the newer one.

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
