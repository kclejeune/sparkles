---
description: Install Sparkles with Homebrew, Nix, Docker Compose, or a Cargo source build, select compile-time features, or add a language library.
---

# Installation

One `sparkles` binary ships the Fuseki-compatible HTTP server, the `/ui/` browser workbench, and standalone storage commands such as bulk loading, backups, dumps, and integrity checks. Sparkles is preparing its `0.1.0` release with a versioned on-disk format. Inspect any installed binary with `sparkles tools version` and take a backup before upgrading an existing data directory across minor `0.x` versions.

## Homebrew (macOS and Linux)

Published GitHub releases update the `kclejeune/homebrew-tap` repository with the `sparkles` server and CLI formula for Apple Silicon macOS and Linux on `x86_64` and `arm64`. The desktop release workflow publishes the macOS desktop application cask for Apple Silicon macOS 11 and later. Formula and cask packages become available as releases are published starting with the `0.1.0` release candidates.

The formula installs the `sparkles` binary, man pages, and shell completions.

```sh
brew install kclejeune/tap/sparkles
```

The formula defines a background service that runs `sparkles serve` bound to `127.0.0.1:3030`. The service initializes its data directory on first start and restarts automatically if the process exits.

```sh
brew services start sparkles
brew services stop sparkles
```

The service stores datasets under `$(brew --prefix)/var/sparkles` and writes standard output and standard error to `$(brew --prefix)/var/log/sparkles.log`.

The cask installs the `Sparkles.app` desktop workbench on Apple Silicon macOS.

```sh
brew install --cask kclejeune/tap/sparkles
```

## Nix and containers

### Nix

Run the server directly from the flake, which bundles `sparkles`, the web UI, shell completions, and man pages.

```sh
nix run github:kclejeune/sparkles -- serve --data-dir ./data
```

The flake publishes prebuilt artifacts through `cache.kclj.io` for supported Linux and macOS targets. To build a headless binary without Node.js or the browser workbench, select the `sparkles-cli` package:

```sh
nix build github:kclejeune/sparkles#sparkles-cli
```

On Linux, the `sparkles-desktop` package builds and wraps the Tauri desktop workbench with the embedded browser UI, desktop entry, and application icons. macOS desktop installs use the Homebrew cask.

```sh
nix run github:kclejeune/sparkles#sparkles-desktop
```

For production NixOS services and Home Manager client setups, see [Choose a deployment](../deploy/choose-a-deployment.md).

### Docker and Compose

The repository includes a multi-stage `Dockerfile` and `compose.yaml` with health checks and opt-in `ocr` and `models-pull` profiles. Build and start the container from a repository checkout, then wait for the readiness probe:

```sh
docker compose up --build -d
curl --retry 5 -fsS http://localhost:3030/api/v1/server/ready
```

The default `compose.yaml` binds the container port strictly to `127.0.0.1:3030` on the host and sets `SPARKLES_ALLOW_OPEN_NETWORK=1` so the server accepts traffic across the container bridge. Remove that variable and mount an authentication file before exposing port `3030` beyond loopback.

To build the OCR image variant that adds pinned PDFium and ONNX Runtime libraries for scanned PDF ingestion, target the `ocr` stage:

```sh
docker build --target ocr -t sparkles:ocr .
```

Kubernetes Helm charts, NixOS modules, and container hardening live in [Choose a deployment](../deploy/choose-a-deployment.md) and [Access control and security](../deploy/access-control.md).

## Source build

### Server build

Compiling from source requires the Rust toolchain pinned in `rust-toolchain.toml` and system CA certificates on Linux. Building the embedded `/ui/` workbench also requires Node.js 24 and pnpm 10 before compiling the Rust server.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
pnpm -C ui install && pnpm -C ui build
cargo build --release --locked -p sparkles-server
export PATH="$PWD/target/release:$PATH"
sparkles --help
```

Skip the `pnpm` step if the host does not need the browser workbench; the server compiles without the UI and serves a placeholder page at `/ui/`. Contributors working inside this repository use `mbx` in place of raw `cargo` to share the host build cache.

### Cargo features

The default `sparkles-server` build enables every standard subsystem, including OWL 2 reasoning, SHACL and ShEx validation, full-text and GeoSPARQL indexes, GraphQL, read-only openCypher and Bolt, MCP, encrypted backups, TLS, `embed-local` for in-process Candle embeddings, and `pdf-ocr` for scanned PDF ingestion. Local embeddings and OCR stay idle until an operator supplies model files and runtime configuration.

To compile a smaller server binary with only selected subsystems, disable default features and list what the deployment needs:

```sh
cargo build --release --locked -p sparkles-server \
  --no-default-features --features "reasoning shacl auth tls"
```

The Docker build accepts the same controls through `--build-arg NO_DEFAULT_FEATURES=1` and `--build-arg FEATURES="..."`.

For embedded Rust applications, the `sparkles` library crate enables no optional features by default. Enable `full` or individual Cargo features such as reasoning, ontology, search, or backups in `Cargo.toml`; see the [Rust library](../reference/libraries/rust.md) reference for the complete feature list.

## Language libraries

Applications that own a local database directory embed the engine in process, while multi-client services connect to a running server over HTTP. All packages build from this repository; see [Libraries overview](../reference/libraries/README.md) for concurrency rules and feature parity.

| Language | Packages |
|---|---|
| [Rust](../reference/libraries/rust.md) | `sparkles` (embedded), `sparkles-client` (HTTP) |
| [Python](../reference/libraries/python.md) | `sparkles-db` (`sparkles`, `sparkles.aio`, `rdflib` store; CPython 3.10+) |
| [Node.js and TypeScript](../reference/libraries/node.md) | `@sparkles-db/engine` (Node.js 22.12+ native addon), `@sparkles-db/client` (HTTP) |
| [JVM and Apache Jena](../reference/libraries/jvm.md) | `sparkles-jena` (`DatasetGraph` over JNI, Java 17+) |

## Next steps

- **First walkthrough:** load data, preview an update, and open the workbench in the [Quick start](quick-start.md).
- **Production setups:** compare containers, Helm, and NixOS in [Choose a deployment](../deploy/choose-a-deployment.md).
- **Terminal tooling:** install shell completions and man pages from [CLI, formatting, and linting](../features/cli-and-formatting.md).
