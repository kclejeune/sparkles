---
description: Install Sparkles with Homebrew, mise, Nix, Docker Compose, or a Cargo source build, select compile-time features, or add a language library.
---

# Installation

One `sparkles` binary ships the Fuseki-compatible HTTP server, the `/ui/` browser workbench, and standalone CLI commands for bulk loads, backups, dumps, and integrity checks. Sparkles 0.1.1-rc.1 ships a versioned on-disk format. Run `sparkles tools version` to inspect an installed binary, and back up existing data directories before upgrading across minor `0.x` versions.

## Homebrew (macOS and Linux)

Stable releases update the `sparkles` server and CLI formula in `kclejeune/homebrew-tap` for Apple Silicon macOS and Linux (`x86_64` and `arm64`). The desktop cask supports Apple Silicon macOS 11 and later. Release candidates ship installers on GitHub and leave both Homebrew packages unchanged.

The formula installs the `sparkles` binary, man pages, and shell completions.

```sh
brew install kclejeune/tap/sparkles
```

It also includes a background service running `sparkles serve` on `127.0.0.1:3030`. The service initializes its data directory on first start and restarts automatically if it exits.

```sh
brew services start sparkles
brew services stop sparkles
```

Datasets live under `$(brew --prefix)/var/sparkles`, and logs write to `$(brew --prefix)/var/log/sparkles.log`.

The cask installs `Sparkles.app` on Apple Silicon macOS.

```sh
brew install --cask kclejeune/tap/sparkles
```

## mise

The GitHub release archives for Apple Silicon macOS and Linux (`x86_64` and
`arm64`) contain `bin/sparkles`. The Windows `x86_64` archive contains
`bin/sparkles.exe`. Install the latest release globally with mise.

```sh
mise use -g github:kclejeune/sparkles
```

To pin Sparkles to version `0.1.1-rc.1` for one project, run this command in the project directory.

```sh
mise use github:kclejeune/sparkles@0.1.1-rc.1
```

## Nix and containers

### Nix

Run the server directly from the flake, which bundles `sparkles`, the web UI, shell completions, and man pages.

```sh
nix run github:kclejeune/sparkles -- serve --data-dir ./data
```

Prebuilt artifacts for supported Linux and macOS targets live in `cache.kclj.io`. Select the `sparkles-cli` package to build a headless binary without Node.js or the browser workbench:

```sh
nix build github:kclejeune/sparkles#sparkles-cli
```

On Linux, `sparkles-desktop` builds the Tauri desktop workbench with the embedded UI, desktop entry, and icons. macOS desktop installs use the Homebrew cask.

```sh
nix run github:kclejeune/sparkles#sparkles-desktop
```

For NixOS services and Home Manager client setups, see [Choose a deployment](../deploy/choose-a-deployment.md).

### Docker and Compose

The repository ships a multi-stage `Dockerfile` and `compose.yaml` with health checks plus opt-in `ocr` and `models-pull` profiles. Build and start the container from a checkout, then wait for readiness:

```sh
docker compose up --build -d
curl --retry 5 -fsS http://localhost:3030/api/v1/server/ready
```

The default `compose.yaml` binds the host port to `127.0.0.1:3030` and sets `SPARKLES_ALLOW_OPEN_NETWORK=1` so traffic crosses the container bridge. Remove that variable and mount an authentication file before exposing port `3030` beyond loopback.

Target the `ocr` stage to add pinned PDFium and ONNX Runtime libraries for scanned PDF ingestion:

```sh
docker build --target ocr -t sparkles:ocr .
```

Kubernetes Helm charts, NixOS modules, and container hardening live in [Choose a deployment](../deploy/choose-a-deployment.md) and [Access control and security](../deploy/access-control.md).

## Source build

### Server build

Building from source requires the Rust toolchain pinned in `rust-toolchain.toml` and system CA certificates on Linux. Building the embedded `/ui/` workbench also requires Node.js 24 and pnpm 10 before compiling the Rust server.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
pnpm -C ui install && pnpm -C ui build
cargo build --release --locked -p sparkles-server
export PATH="$PWD/target/release:$PATH"
sparkles --help
```

Skip the `pnpm` step when the host does not need the browser workbench. The server still compiles and serves a placeholder page at `/ui/`. Contributors working inside this repository use `mbx` in place of raw `cargo` to share the host build cache.

### Cargo features

The default `sparkles-server` build enables all standard subsystems: OWL 2 reasoning, SHACL and ShEx validation, full-text and GeoSPARQL indexes, GraphQL, read-only openCypher and Bolt, MCP, encrypted backups, and TLS. It also includes `embed-local` for in-process Candle embeddings and `pdf-ocr` for scanned PDF ingestion, which stay idle until configured with model files.

Disable default features and list only what the deployment needs to compile a smaller binary:

```sh
cargo build --release --locked -p sparkles-server \
  --no-default-features --features "reasoning shacl auth tls"
```

Docker builds accept the same controls through `--build-arg NO_DEFAULT_FEATURES=1` and `--build-arg FEATURES="..."`.

For embedded Rust applications, the `sparkles` crate enables no optional features by default. Use the `full` feature bundle in `Cargo.toml` to enable the standard library feature bundle.

The server enables `text-cjk-dict`, `geo-epsg`, and `backup-encryption` separately.

Alternatively, enable individual Cargo features such as `reasoning`, `ontology`, `text`, or `backup`. See the [Rust library](../reference/libraries/rust.md) reference for the full list.

## After installation

### Language libraries

Applications that own a local database directory embed the engine in process, while multi-client services connect over HTTP. All packages build from this repository; see [Libraries overview](../reference/libraries/README.md) for concurrency rules and feature parity.

| Language | Packages |
|---|---|
| [Rust](../reference/libraries/rust.md) | `sparkles` (embedded), `sparkles-client` (HTTP) |
| [Python](../reference/libraries/python.md) | `sparkles-db` (`sparkles`, `sparkles.aio`, `rdflib` store; CPython 3.10+) |
| [Node.js and TypeScript](../reference/libraries/node.md) | `@sparkles-db/engine` (Node.js 22.12+ native addon), `@sparkles-db/client` (HTTP) |
| [JVM and Apache Jena](../reference/libraries/jvm.md) | `sparkles-jena` (`DatasetGraph` over JNI, Java 17+) |

### Next steps

- Load data, preview an update, and open the workbench in the [Quick start](quick-start.md).
- Compare containers, Helm, and NixOS in [Choose a deployment](../deploy/choose-a-deployment.md).
- Install shell completions and man pages from [CLI, formatting, and linting](../features/cli-and-formatting.md).
