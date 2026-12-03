# Contributing to Sparkles

Sparkles keeps its engineering rules in [AGENTS.md](AGENTS.md) and its build, test, binding
and release reference in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md). Read both before opening
a pull request. Design specifications live under [docs/specs/README.md](docs/specs/README.md)
and prioritized work lives in [docs/ROADMAP.md](docs/ROADMAP.md).

## Toolchain and builds

The repository pins Rust and its components (`rustfmt`, `clippy`, `rust-src` and the
`wasm32-unknown-unknown` target) in [rust-toolchain.toml](rust-toolchain.toml) and task tools
in [mise.toml](mise.toml). Nix users can enter the pinned development shell with `nix develop`.

Builds use Mr. Boxington (`mbx`) in place of raw `cargo` so compiler outputs are shared across
worktrees on a host without colliding on active targets. Install it once with
`mise install mr-boxington`, then run `mbx check`, `mbx build`, `mbx test` and
`mbx nextest run`. Leave `MBX_CACHE_DIR`, `CARGO_TARGET_DIR` and `--target-dir` unset for
ordinary worktree builds so the shared cache and managed `target` symlink stay active.

## Editor setup

Because the workspace is large and Boxington manages the top-level `target` symlink, the
repository checks in conservative `rust-analyzer` defaults in
[.vscode/settings.json](.vscode/settings.json) and [.zed/settings.json](.zed/settings.json):

- `check.workspace = false` and `check.allTargets = false` restrict check-on-save to the
  active crate instead of running a full-workspace test-target check on every edit.
- `files.excludeDirs` skips `.artifacts`, `target`, `vendor`, `ui/node_modules`,
  `js/node_modules` and `jvm/.gradle`.

Leave `rust-analyzer.cargo.targetDir` unset rather than passing an explicit `--target-dir`
inside Boxington's managed target, and route editor Cargo invocations through the matching
Boxington shim when sharing compiler artifacts with terminal builds.

The Python, FFI and Node binding crates (`crates/sparkles-py`, `crates/sparkles-ffi`,
`crates/sparkles-node`) are separate Cargo workspaces; add their `Cargo.toml` paths to
`rust-analyzer.linkedProjects` locally when editing bindings.

## Inner loop and verification

Iterate with targeted crate runs while editing:

```sh
mbx nextest run -p <crate> <test_filter>
mbx clippy -p <crate> --all-targets -- -D warnings
```

Before proposing a change, run the fast gate narrowed to the branch diff or the full fast gate:

```sh
scripts/ci.sh --fast --changed origin/main
mise run ci:fast
```

Run the matching binding or UI mise task (`py:test`, `jvm:test`, `node:test`,
`node:client:check`, `ui:test`) whenever a change touches those packages, and run the W3C
conformance suites (`mise run test:w3c`, `test:shacl`, `test:shex`) when changing query or
validation behaviour. See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md#testing) for the full
test matrix.

## Commits, docs and reviews

Commit in logical chunks that compile and pass their tests, without attribution trailers.
When a feature or roadmap item lands, update its specification's Outcome section,
[docs/FEATURES.md](docs/FEATURES.md), affected feature guides and [docs/ROADMAP.md](docs/ROADMAP.md)
in the same change, following the documentation style and review rules in
[AGENTS.md](AGENTS.md).
