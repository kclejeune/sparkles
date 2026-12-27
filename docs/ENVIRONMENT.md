---
description: Environment variables read by Sparkles binaries, libraries, language bindings, web UI and test harnesses, mapped to CLI flags.
---

# Environment variables

This reference documents the active environment variables read by Sparkles binaries,
libraries, bindings, the web UI, and repository harnesses. Command-line flags take
precedence over the corresponding environment variables unless noted otherwise.

User-configured secret references such as `--secrets-key env:VAR`,
`--embedding-secret NAME=env:VAR`, S3 backup `Credentials::Env`, model provider API
keys, and notification webhook secrets also read whichever environment variable name an
operator supplies.

## Contents

* [Server, CLI, and HTTP runtime](#server-cli-and-http-runtime)
* [Storage, query execution, search, and reasoning](#storage-query-execution-search-and-reasoning)
* [Models, embeddings, and agent memory](#models-embeddings-and-agent-memory)
* [Logging and OpenTelemetry](#logging-and-opentelemetry)
* [Bindings, web UI, and memory import adapters](#bindings-web-ui-and-memory-import-adapters)
* [System, cloud, and credential variables](#system-cloud-and-credential-variables)
* [Diagnostics, fault injection, and conformance harnesses](#diagnostics-fault-injection-and-conformance-harnesses)

## Server, CLI, and HTTP runtime

These variables configure `sparkles serve`, remote CLI subcommands, the Rust HTTP client,
and the container health check.

| Variable | Default | Valid values | Subsystem | Purpose |
|---|---|---|---|---|
| `SPARKLES_SERVER` | Saved `default_server` in `credentials.toml` | HTTP or HTTPS base URL | `crates/sparkles-client`, `crates/sparkles-server`, `crates/sparkles-runtime`, `crates/sparkles-mcp` | Supplies the default server URL for remote CLI commands and `Client::from_env`. |
| `SPARKLES_IRI_MODE` | `strict` | Case-insensitive `strict` or `lenient` | `crates/sparkles-server`, `crates/sparkles-owl/examples/el_classify.rs` | Selects IRI validation for functional-style and OWL/XML files in `sparkles ontology` and `el_classify`. The `--iri-mode` option takes precedence. |
| `SPARKLES_TOKEN` | Saved token in `credentials.toml` | Non-empty bearer token string | `crates/sparkles-client`, `crates/sparkles-runtime`, `crates/sparkles-lsp` | Overrides the stored bearer token for remote CLI requests, client builders, and the language server. |
| `SPARKLES_TLS_PROFILE` | `hybrid` | `hybrid`, `hybrid-only`, `post-quantum`, `cnsa2`, `classical` or `legacy` | `crates/sparkles-tls`, `crates/sparkles-server` | Selects the [TLS profile](USAGE.md#tls-profiles) of the listener, server connections and replication. |
| `SPARKLES_TLS_IDENTITY` | Unset | Path of a PEM file with a certificate and its private key | `crates/sparkles-tls`, `crates/sparkles-server` | Presents a client certificate to a server that asks for one. |
| `SPARKLES_TLS_PKCS11_MODULE` | Unset | Absolute path of a PKCS#11 module | `crates/sparkles-tls`, `crates/sparkles-server` | Loads the module that holds the client certificate's key. |
| `SPARKLES_TLS_PKCS11_URI` | Unset | RFC 7512 `pkcs11:` URI | `crates/sparkles-tls`, `crates/sparkles-server` | Chooses the token and certificate when there are several. |
| `SPARKLES_TLS_PKCS11_PIN` | Unset, which asks on the terminal | Non-empty PIN string | `crates/sparkles-tls`, `crates/sparkles-server` | Supplies the token's user PIN. |
| `SPARKLES_ALLOW_OPEN_NETWORK` | `false` | Case-insensitive `true`, `false`, `t`, `f`, `yes`, `no`, `y`, `n`, `on`, `off`, `1`, or `0` | `crates/sparkles-server`, `crates/sparkles-runtime/src/exposure.rs` | Allows `serve` to bind to a non-loopback address without `--auth-config`. |
| `SPARKLES_WATCH_CONFIG` | Unset, which watches on Unix when a reloadable file is given | Case-insensitive `true`, `false`, `t`, `f`, `yes`, `no`, `y`, `n`, `on`, `off`, `1`, or `0` | `crates/sparkles-server/src/cli/commands/serve.rs` | Sets whether `serve` polls its settings, model, auth, backup, rate-limit, replication and peer roster files every two seconds and reloads on change. |
| `SPARKLES_SECRETS_KEY` | `credential:sparkles-secrets-key`, else `<data>/secrets.key`, or plaintext without `backup` feature | `file:PATH`, `env:VAR`, `credential:NAME`, `command:CMD`, or `none` | `crates/sparkles-server`, `crates/sparkles-runtime/src/settings/secrets.rs` | Selects the source for the 32-byte sealing key on `serve`, `secrets unseal`, and the current key on `secrets rekey`. Explicit sources other than `none` require the `backup` feature, while `none` keeps plaintext storage. |
| `SPARKLES_BACKUP_CONFIG` | `$XDG_CONFIG_HOME/sparkles/backup.toml` for CLI, unset for `serve` | Filesystem path | `crates/sparkles-server/src/cli/commands/backup/repo.rs`, `crates/sparkles-server/src/lib.rs` | Names the TOML backup repository and policy file for `serve` and `sparkles backup`. |
| `SPARKLES_SEGMENT_TIER_CONFIG` | Unset, which keeps every index file local | Filesystem path | `crates/sparkles-server/src/cli/commands/serve.rs` | Names the TOML file with the S3 bucket and local cache of the [segment tier](USAGE.md#segment-tier) for `serve`. |
| `SPARKLES_STREAM_IDLE_TIMEOUT` | `60` | Finite positive seconds yielding a representable nonzero duration and monotonic deadline | `crates/sparkles-server/src/lib.rs` | Limits how long ready streamed HTTP response bytes or EOF may remain unread before closing. |
| `SPARKLES_STREAM_TRANSFER_TIMEOUT` | Unset, with no absolute cap | Finite positive seconds yielding a representable nonzero duration and monotonic deadline | `crates/sparkles-server/src/lib.rs` | Sets an optional absolute transfer deadline for streamed HTTP responses. |
| `SPARKLES_UI_DIR` | Unset, using embedded UI assets | Non-empty directory path | `crates/sparkles-server/src/ui.rs` | Serves web UI static assets from disk instead of the build-time embedded bundle. |
| `SPARKLES_HEALTHCHECK_PORT` | `3030` | TCP port number | `scripts/docker-healthcheck.sh` | Sets the loopback port probed by the container health check against `/$/ready`. |
| `SPARKLES_HEALTHCHECK_URL` | `127.0.0.1:$SPARKLES_HEALTHCHECK_PORT` | URL or `HOST:PORT` | `scripts/docker-healthcheck.sh` | Overrides the full target address probed by the container health check. |

## Storage, query execution, search, and reasoning

These variables select the index format and tune SPARQL planning, full-text
dictionaries, spatial projections, and the query thread pool.

| Variable | Default | Valid values | Subsystem | Purpose |
|---|---|---|---|---|
| `SPARKLES_DISABLE_OPTIMIZATIONS` | Unset, with all default optimizations enabled | `all` or comma-separated names from `Optimizations::NAMES` | `crates/sparkles-core/src/sparql/ctx.rs` | Disables named SPARQL planner and executor fast paths process-wide. Unknown names log a warning. |
| `SPARKLES_INDEX_FORMAT` | `partitioned` | `flat`, `partitioned`, or `lsm` (Unix only) | `crates/sparkles-core/src/builder.rs` | Selects the index format of the first index build of a new persistent dataset. Datasets with an index keep their format. The aliases `5`, `6` and `7` are accepted, and other values log a warning. |
| `SPARKLES_GEO_CRS` | Unset, using built-in CRSs only | Path to a JSON CRS definition file | `crates/sparkles-server/src/lib.rs` | Loads custom projected GeoSPARQL coordinate reference systems mapping IRIs to proj4 definitions. |
| `SPARKLES_TEXT_DICTS` | `<data>/text-dicts` on `serve`, or `data/text-dicts` in `sparkles-text` | Non-empty directory path | `crates/sparkles-text/src/dict.rs`, `crates/sparkles-server/src/lib.rs` | Locates installed `.sdict` dictionaries and user dictionary sidecars for `ja-dict`, `zh-dict`, and `ko-dict`. |
| `RAYON_NUM_THREADS` | System parallelism, or hybrid performance-core reserve on `serve` | Positive integer | `crates/sparkles-server/src/lib.rs` | Sizes Rayon's global query thread pool and overrides hybrid CPU automatic sizing on `serve`. |

## Models, embeddings, and agent memory

These variables control local model snapshots, Hugging Face Hub access, Candle worker
confinement, and `sparkles memory` commands.

| Variable | Default | Valid values | Subsystem | Purpose |
|---|---|---|---|---|
| `SPARKLES_MODELS_DIR` | `<data>/models` on `serve`, or `data/models` in `sparkles models` | Non-empty directory path | `crates/sparkles-runtime/src/model_store.rs`, `crates/sparkles-server/src/cli/commands/models.rs` | Locates the local model store holding pinned snapshots and manifests. |
| `SPARKLES_MODELS_DOWNLOAD` | `off` | `off` or `on` | `crates/sparkles-runtime/src/model_store.rs` | Controls whether `serve` may download missing pinned snapshots named by local embedding providers. |
| `SPARKLES_HUB_ENDPOINT` | `https://huggingface.co` | HTTP or HTTPS base URL | `crates/sparkles-server/src/cli/commands/models.rs`, `crates/sparkles-runtime/src/model_store.rs` | Overrides the Hugging Face Hub base URL for mirrors during model pulls. |
| `HF_TOKEN` | Unset | Non-empty Hub token string | `crates/sparkles-server/src/cli/commands/models.rs`, `crates/sparkles-runtime/src/model_store.rs` | Authenticates gated or private Hugging Face Hub downloads when `--hub-token-file` is omitted. |
| `CANDLE_NUM_THREADS` | `1` via `confine_candle_threads` | Positive integer | `crates/sparkles-embed/src/lib.rs` | Controls Candle's internal kernel thread count. `confine_candle_threads` preserves any operator-supplied value. |
| `CANDLE_CPU_MASK` | Process affinity list up to `available_parallelism` on Linux | Comma-separated CPU indices such as `0,1,2` | `crates/sparkles-embed/src/lib.rs` | Sets Candle's CPU mask on Linux. `confine_candle_threads` preserves any operator-supplied value. |
| `SPARKLES_MEMORY_DATASET` | `dataset` in `memory.toml` | Dataset name | `crates/sparkles-mcp/src/memory_cmd/mod.rs` | Selects the default dataset for `sparkles memory` subcommands when `--dataset` is omitted. |
| `SPARKLES_MEMORY_WATCH_EVENTS` | Unset, running indefinitely | Non-negative 64-bit integer | `crates/sparkles-mcp/src/memory_cmd/ops.rs` | Stops `sparkles memory sync --watch` once completed sync cycles reach the limit. The initial sync always runs and counts toward it, even at `0`. |

## Logging and OpenTelemetry

`RUST_LOG` controls standard-error log filtering across CLI and server commands. The
OpenTelemetry variables configure OTLP export in `crates/sparkles-runtime/src/otel/sdk.rs`.
Standard OpenTelemetry SDK variables such as `OTEL_TRACES_SAMPLER`,
`OTEL_TRACES_SAMPLER_ARG`, and `OTEL_EXPORTER_OTLP_HEADERS` are also honored by the
underlying OpenTelemetry crates.

| Variable | Default | Valid values | Subsystem | Purpose |
|---|---|---|---|---|
| `RUST_LOG` | `sparkles=info,sparkles_server=info,tower_http=warn` for `serve`, `load`, and `compact`. `warn` for `load` and `compact` with `--quiet`, and for `compact` and a local `load` on a terminal. `warn,sparkles::audit=info` for `dataset` and `branch`. `warn` otherwise. | `tracing_subscriber` filter directives | `crates/sparkles-server/src/lib.rs` | Sets log level and target filters written to standard error. |
| `OTEL_SDK_DISABLED` | `false` | Case-insensitive `true` disables export. Other values allow initialization to proceed. | `crates/sparkles-runtime/src/otel/sdk.rs` | Disables all OpenTelemetry exporters even when configured. Export otherwise still requires `--otel`, an OTLP endpoint, or an `otlp` exporter setting. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Unset | Collector URL | `crates/sparkles-runtime/src/otel/sdk.rs` | Sets the shared OTLP collector endpoint and activates OpenTelemetry export. |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | Unset | Collector URL | `crates/sparkles-runtime/src/otel/sdk.rs` | Sets the trace-specific OTLP endpoint and activates OpenTelemetry export. |
| `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` | Unset | Collector URL | `crates/sparkles-runtime/src/otel/sdk.rs` | Sets the metric-specific OTLP endpoint and activates OpenTelemetry export. |
| `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` | Unset | Collector URL | `crates/sparkles-runtime/src/otel/sdk.rs` | Sets the log-specific OTLP endpoint and activates OpenTelemetry export. |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | `http/protobuf` | `http/protobuf` or `grpc` | `crates/sparkles-runtime/src/otel/sdk.rs` | Selects the default OTLP transport protocol shared across traces, metrics, and logs. |
| `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL` | Value of `OTEL_EXPORTER_OTLP_PROTOCOL` | `http/protobuf` or `grpc` | `crates/sparkles-runtime/src/otel/sdk.rs` | Overrides the OTLP transport protocol for trace export. |
| `OTEL_EXPORTER_OTLP_METRICS_PROTOCOL` | Value of `OTEL_EXPORTER_OTLP_PROTOCOL` | `http/protobuf` or `grpc` | `crates/sparkles-runtime/src/otel/sdk.rs` | Overrides the OTLP transport protocol for metric export. |
| `OTEL_EXPORTER_OTLP_LOGS_PROTOCOL` | Value of `OTEL_EXPORTER_OTLP_PROTOCOL` | `http/protobuf` or `grpc` | `crates/sparkles-runtime/src/otel/sdk.rs` | Overrides the OTLP transport protocol for log export. |
| `OTEL_TRACES_EXPORTER` | `otlp` when OpenTelemetry is active | Comma-separated `otlp` or `none` | `crates/sparkles-runtime/src/otel/sdk.rs` | Enables or disables OTLP trace export. Setting `otlp` activates OpenTelemetry. |
| `OTEL_METRICS_EXPORTER` | `otlp` when OpenTelemetry is active | Comma-separated `otlp` or `none` | `crates/sparkles-runtime/src/otel/sdk.rs` | Enables or disables OTLP metric export. Setting `otlp` activates OpenTelemetry. |
| `OTEL_LOGS_EXPORTER` | Value of `--otel-logs`, off by default | Comma-separated `otlp` or `none` | `crates/sparkles-runtime/src/otel/sdk.rs` | Enables or disables OTLP log export. Setting `otlp` activates OpenTelemetry. |
| `OTEL_SERVICE_NAME` | `sparkles` unless set in `OTEL_RESOURCE_ATTRIBUTES` | Non-empty string | `crates/sparkles-runtime/src/otel/sdk.rs` | Sets the OpenTelemetry `service.name` resource attribute. |
| `OTEL_RESOURCE_ATTRIBUTES` | Unset | Comma-separated `key=value` pairs | `crates/sparkles-runtime/src/otel/sdk.rs` | Supplies additional OpenTelemetry resource attributes and can override `service.name`. |

## Bindings, web UI, and memory import adapters

These variables configure the Node.js native loader, the web UI development proxy and
WASM bundle switches, and coding-assistant root directories scanned by `sparkles memory`.

| Variable | Default | Valid values | Subsystem | Purpose |
|---|---|---|---|---|
| `SPARKLES_NODE_NATIVE` | Unset, using bundled local or platform `.node` package | Path to a compiled `.node` addon | `js/engine/src/native.ts` | Overrides the native addon binary loaded by `@sparkles-rdf/engine`. |
| `SPARKLES_API` | `http://localhost:3030` | HTTP or HTTPS base URL | `ui/vite.config.ts` | Sets the backend Sparkles server proxied by the Vite development and preview servers. |
| `VITE_FMT_WASM` | Unset, loading the WASM formatter when built | `off` disables formatter WASM loading | `ui/src/lib/fmt-wasm.ts` | Disables the browser formatter's use of the WASM module while keeping query-builder pattern loading when built. |
| `VITE_PATTERN_WASM` | Unset, loading pattern WASM when built | `off` disables pattern WASM loading | `ui/src/lib/fmt-wasm.ts` | Disables the visual query builder's use of the WASM module. Setting both `VITE_FMT_WASM=off` and `VITE_PATTERN_WASM=off` removes both load paths. |
| `SPARKLES_CLAUDE_MANAGED_DIR` | `/Library/Application Support/ClaudeCode` on macOS, or `/etc/claude-code` elsewhere | Non-empty directory path | `crates/sparkles-memory-import/src/adapters.rs` | Overrides the directory scanned for Claude Code's managed `CLAUDE.md` file. |
| `CLAUDE_CONFIG_DIR` | `$HOME/.claude` | Non-empty directory path | `crates/sparkles-memory-import/src/adapters.rs` | Overrides the Claude Code configuration directory scanned for transcripts and project memory. |
| `CODEX_HOME` | `$HOME/.codex` | Non-empty directory path | `crates/sparkles-memory-import/src/adapters.rs` | Overrides the Codex configuration directory scanned during memory import. |
| `GEMINI_CLI_HOME` | `$HOME` | Non-empty directory path | `crates/sparkles-memory-import/src/adapters.rs` | Overrides the parent directory containing `.gemini` scanned during memory import. |
| `COPILOT_HOME` | `$HOME/.copilot` | Non-empty directory path | `crates/sparkles-memory-import/src/adapters.rs` | Overrides the Copilot configuration directory scanned during memory import. |
| `AIDER_CHAT_HISTORY_FILE` | `.aider.chat.history.md` | Relative or absolute file path | `crates/sparkles-memory-import/src/transcripts/aider.rs` | Adds an explicit Aider chat history path checked under each project directory. |

## System, cloud, and credential variables

Sparkles honors standard operating-system, XDG Base Directory, systemd, and AWS
environment variables where applicable.

| Variable | Default | Valid values | Subsystem | Purpose |
|---|---|---|---|---|
| `CREDENTIALS_DIRECTORY` | Unset | Directory path set by systemd | `crates/sparkles/src/backup/keys.rs`, `crates/sparkles-runtime/src/settings/secrets.rs` | Resolves `credential:NAME` sources for backup encryption keys and runtime secret sealing. |
| `XDG_CONFIG_HOME` | `$HOME/.config` | Non-empty directory path, absolute for `backup.toml` | `crates/sparkles-client`, `crates/sparkles-server`, `crates/sparkles-mcp` | Locates `sparkles/credentials.toml`, `sparkles/backup.toml`, and `sparkles/memory.toml`. |
| `XDG_CACHE_HOME` | `$HOME/.cache` | Absolute directory path | `crates/sparkles-server/src/cli/commands/backup/repo.rs` | Locates the backup manifest cache under `sparkles/backup`. |
| `XDG_STATE_HOME` | `$HOME/.local/state` | Non-empty directory path | `crates/sparkles-mcp/src/memory_cmd/sync.rs` | Locates `sparkles memory sync` state files under `sparkles/memory`. |
| `HOME` | Unset | Directory path | `crates/sparkles-client`, `crates/sparkles-server`, `crates/sparkles-mcp`, `crates/sparkles-memory-import` | Supplies the fallback home directory for XDG paths and coding-assistant roots. |
| `USER` | `LOGNAME`, `local`, or `unknown` depending on caller | Non-empty username string | `crates/sparkles-runtime`, `crates/sparkles-server`, `crates/sparkles-mcp` | Populates local principal attribution in audit logs, CLI provenance, and MCP memory writes. |
| `LOGNAME` | `unknown` | Non-empty username string | `crates/sparkles-runtime/src/audit.rs` | Serves as the fallback local audit actor name when `USER` is unset. |
| `HOSTNAME` | Subsystem fallback | Non-empty hostname string | `crates/sparkles-runtime` | Read first by `auth login` and replication before `/etc/hostname` or `replica`. Used as fallback after `/proc/sys/kernel/hostname` in notifications and after `/etc/hostname` in OpenTelemetry. |
| `COMPUTERNAME` | `unknown` | Non-empty hostname string | `crates/sparkles-backup/src/lock.rs` | Provides the non-Unix fallback host name recorded in backup repository lock holders. |
| `BROWSER` | `open` on macOS, `rundll32` on Windows, or `xdg-open` elsewhere | Executable name or path | `crates/sparkles-runtime/src/remote/login.rs` | Overrides the browser command launched by `sparkles auth login`. |
| `DISPLAY` | Unset | Non-empty X11 display string | `crates/sparkles-runtime/src/remote/login.rs` | Indicates an X11 desktop session on Unix when deciding whether `sparkles auth login` can open a browser. |
| `WAYLAND_DISPLAY` | Unset | Non-empty Wayland socket name | `crates/sparkles-runtime/src/remote/login.rs` | Indicates a Wayland desktop session on Unix when deciding whether `sparkles auth login` can open a browser. |
| `SSH_CONNECTION` | Unset | Any non-empty value | `crates/sparkles-runtime/src/remote/login.rs` | Forces `sparkles auth login` to use the RFC 8628 device flow instead of launching a browser. |
| `SSH_TTY` | Unset | Any non-empty value | `crates/sparkles-runtime/src/remote/login.rs` | Forces `sparkles auth login` to use the RFC 8628 device flow instead of launching a browser. |
| `VISUAL` | `$EDITOR`, else `vi` | Shell command string | `crates/sparkles-server/src/cli/commands/settings.rs` | Selects the preferred interactive editor launched by `sparkles settings edit`. |
| `EDITOR` | `vi` | Shell command string | `crates/sparkles-server/src/cli/commands/settings.rs` | Selects the fallback interactive editor launched by `sparkles settings edit` when `VISUAL` is unset. |
| `AWS_REGION` | `AWS_DEFAULT_REGION` | AWS region identifier | `crates/sparkles-backup/src/repo.rs` | Supplies the fallback S3 region with explicit credentials. `Credentials::Default` also reads standard AWS SDK environment variables via `AmazonS3Builder::from_env`. |
| `AWS_DEFAULT_REGION` | Unset | AWS region identifier | `crates/sparkles-backup/src/repo.rs` | Supplies the secondary fallback S3 region when both repository `region` and `AWS_REGION` are unset. |

## Diagnostics, fault injection, and conformance harnesses

Use these switches to diagnose request scheduling, read-ahead, reasoning and group
commit. Fault injection and binding probes require test features. The
[development guide](DEVELOPMENT.md) covers conformance suites and build settings.

| Variable | Default | Valid values | Subsystem | Purpose |
|---|---|---|---|---|
| `SPARKLES_NO_IN_PLACE` | Unset, enabled on multi-threaded runtimes | Any value disables in-place runs | `crates/sparkles-http/src/inline.rs` | Routes all blocking HTTP request work to the blocking thread pool instead of running quick requests in place. |
| `SPARKLES_IO_HINTS` | `on` | `off`, `0`, or `false` disables hints. Any other value enables them. | `crates/sparkles-core/src/index.rs` | Controls kernel random-access and range read-ahead hints on memory-mapped index and vocabulary files. |
| `SPARKLES_GROUP_COMMIT` | `on` | `on`, `true`, `yes`, `1`, empty, or `off`, `false`, `no`, `0` | `crates/sparkles-server/src/lib.rs` | Enables or disables shared disk synchronization for concurrent commits. |
| `DLTRACE` | Unset, off | Any value enables tracing | `crates/sparkles-owl/src/classify/dl_rules.rs` | Prints OWL DL classification derivation traces to standard error. |
| `SPARKLES_ROOTED_MARKER_DIAG` | Unset, off | `1` for summary, `2` for per-pair detail | `crates/sparkles-owl/src/classify/dl_root.rs` | Emits rooted nominal marker diagnostics during OWL classification. |
| `SPARKLES_TIERD_DATA_DIAG` | Unset, off | `1` enables diagnostics | `crates/sparkles-owl/src/classify/mod.rs` | Logs OWL Tier-D datatype-checker decisions to standard error. |
| `SPARKLES_FMT_FAULT` | Unset, off | `drop-token` | `crates/sparkles-fmt/src/check/mod.rs` | Injects a dropped-token fault in `sparkles-fmt` when compiled with the `fault-injection` feature. |
| `SPARKLES_TEST_ALGO_STATS_DIR` | Unset | Directory path containing `armed` | `crates/sparkles-node/src/admin/algo_stats_probe.rs` | Arms the feature-gated filesystem acknowledgement probe for isolated Node.js algorithm tests. |
| `SPARKLES_TEST_JVM_ALGORITHM_DIR` | Unset | Directory path containing `armed.json` | `crates/sparkles-ffi/src/algorithms/probe.rs` | Arms the feature-gated filesystem acknowledgement probe for isolated JVM algorithm tests. |
| `SPARKLES_W3C_DIR` | Unset, falling back to sibling Jena checkout or skipping | Path to `rdf-tests-cg/sparql` | `crates/sparkles-core/tests/w3c.rs`, `crates/sparkles/tests/nesting.rs` | Points the W3C SPARQL conformance suite and formatter corpus tests at fetched test files. |
| `SPARKLES_W3C_FILTER` | Unset, running all tests | Test IRI substring | `crates/sparkles-core/tests/w3c.rs` | Runs only W3C SPARQL conformance tests whose identifier contains the given substring. |
| `SPARKLES_W3C_VERBOSE` | Unset, off | Any value enables verbose output | `crates/sparkles-core/tests/w3c.rs` | Prints detailed failure output during W3C SPARQL conformance runs. |
| `SPARKLES_W3C_SPILL` | Unset, running in memory | `plain` or `encrypted` | `crates/sparkles-core/tests/w3c.rs` | Runs cursor-mode W3C SPARQL conformance tests with temporary disk spill. Any other value, including an empty string, fails the test. |
| `SPARKLES_W3C_AGGREGATE_ERRORS` | Unset, using engine default | `jena`, `sparkles`, or `spec` | `crates/sparkles-core/tests/w3c.rs` | Selects the aggregate error handling mode used across W3C SPARQL conformance queries and updates. |
| `SPARKLES_RDF_TESTS_DIR` | `$SPARKLES_W3C_DIR/../rdf`, else sibling checkout | Path to `rdf-tests-cg/rdf` | `crates/sparkles-fmt/tests/corpus/rdf.rs` | Points RDF syntax corpus tests at the W3C RDF test suite directory. |
| `SPARKLES_OWL2_TESTS` | Unset, skipping OWL 2 suite. The OWL 2 RL test reads `.artifacts/test-suites/w3c/owl2-tests/all.rdf` when it exists. | Path to W3C OWL 2 `all.rdf` | `crates/sparkles-owl/tests/w3c_owl.rs`, `crates/sparkles-reasoner/tests/integration/w3c_owl_ql.rs`, `crates/sparkles-reasoner/tests/w3c_owl2_rl.rs` | Points the OWL 2 classification, OWL 2 QL rewriting and OWL 2 RL conformance tests at the W3C OWL 2 suite. |
| `SPARKLES_TEST_SOFTHSM` | Unset | Path of SoftHSM's PKCS#11 module | `crates/sparkles-tls/tests/pkcs11.rs` | Enables the software-token handshake test. Set `SPARKLES_BIN` to the CLI executable to include the mutual TLS probe. |
| `SPARKLES_JSONLD_SUITES` | `.artifacts/test-suites/w3c`, skipping the suites when it is absent | Directory holding `json-ld-api` and `json-ld-framing` | `crates/sparkles-io/tests/jsonld_w3c.rs` | Points the JSON-LD conformance tests at the W3C JSON-LD 1.1 suites. |
| `SPARKLES_JSONLD_SUITES` | `.artifacts/test-suites/w3c`, skipping the suites when they are absent. A directory that is set must hold them. | Directory holding `json-ld-api` and `json-ld-framing` | `crates/sparkles-io/tests/jsonld_w3c.rs` | Points the JSON-LD conformance tests at the W3C JSON-LD 1.1 suites. |
| `SPARKLES_JSONLD_FILTER` | Unset, running all tests | Test identifier substring | `crates/sparkles-io/tests/jsonld_w3c.rs` | Runs only W3C JSON-LD conformance tests whose identifier contains the given substring. |
| `SPARKLES_JSONLD_VERBOSE` | Unset, off | Any value enables verbose output | `crates/sparkles-io/tests/jsonld_w3c.rs` | Also prints the skipped tests and the known failures of W3C JSON-LD conformance runs. |
| `SPARKLES_TCK_DIR` | Unset, skipping the TCK | Path to the `tck` directory of an openCypher checkout | `crates/sparkles-cypher/tests/tck.rs` | Points the openCypher conformance test at the TCK. |
| `SPARKLES_TCK_REQUIRED` | Unset, off | Any value makes the run required | `crates/sparkles-cypher/tests/tck.rs` | Fails the TCK test instead of skipping it when `SPARKLES_TCK_DIR` names no checkout. `mise run test:tck` sets it. |
| `SPARKLES_TCK_SUGGEST` | Unset, off | Any value enables suggestions | `crates/sparkles-cypher/tests/tck.rs` | Prints an exclusion entry for each TCK scenario that fails and is not listed. |
| `SPARKLES_SHACL_TESTS` | Sibling Jena SHACL test directory | Path to W3C SHACL `std` directory | `crates/sparkles-shacl/tests/w3c_shacl.rs` | Points SHACL conformance and formatter tests at the W3C SHACL test suite. |
| `SPARKLES_SHACL_FILTER` | Unset, running all tests | Test identifier substring | `crates/sparkles-shacl/tests/w3c_shacl.rs` | Runs only W3C SHACL conformance tests matching the given substring. |
| `SPARKLES_SHACL_VERBOSE` | Unset, off | Any value enables verbose output | `crates/sparkles-shacl/tests/w3c_shacl.rs` | Prints both expected and actual SHACL validation reports on failure. |
| `SPARKLES_SHEX_TESTS` | Sibling Jena ShEx test directory | Path to ShEx `spec` directory | `crates/sparkles-shex/tests/shextest.rs` | Points ShEx conformance tests at the ShEx specification test suite. |
| `SPARKLES_SHEX_FILTER` | Unset, running all tests | Test identifier substring | `crates/sparkles-shex/tests/shextest.rs` | Runs only ShEx conformance tests matching the given substring. |
| `SPARKLES_SHEX_VERBOSE` | Unset, off | Any value enables verbose output | `crates/sparkles-shex/tests/shextest.rs` | Prints detailed diagnostics for failing ShEx conformance cases. |
