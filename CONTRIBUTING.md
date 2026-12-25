# Contributing to Sparkles

Sparkles keeps its engineering rules in [AGENTS.md](AGENTS.md) and its build, test, binding
and release reference in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md). Read both before opening
a pull request. Design specifications live under [docs/specs/README.md](docs/specs/README.md)
and prioritized work lives in [docs/ROADMAP.md](docs/ROADMAP.md).

For a first local query, start with the [getting started guide](docs/GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui).
The instructions below cover changes to Sparkles itself.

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

To check packages affected by the branch, run the first command below. The second checks the entire workspace.

```sh
scripts/ci.sh --fast --changed origin/main

# Alternatively, check the entire workspace.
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
[docs/FEATURES.md](docs/FEATURES.md), affected feature guides and the [numbered roadmap entry](docs/ROADMAP-DETAILS.md)
in the same change, following the documentation style and review rules in
[AGENTS.md](AGENTS.md).

## Keeping product documentation useful

Start with the task that changed. The [style guide](docs/contributing/style-guide.md)
sets the form of a page and provides templates, and the
[documentation map](docs/contributing/documentation-map.md) says which section owns it.
Give each fact one home and link to it from the other guides. When moving a page, update
its callers and preserve useful deep links.

Run affected examples against the build under review from an empty store.
Check the output that matters to the reader. For example, the
[local quick start](docs/GETTING-STARTED.md#local-quick-start) checks which
services require approval, which proof tree justifies the derivation and which
contradictory write fails `--check`. Update screenshots and diagrams when the
workflow changes.

Keep measurements in the relevant [workload report](docs/benchmarks/README.md).
When citing a result, identify the workload, scale and limits that affect its
interpretation. Check generated reports with `python3 scripts/bench-docs.py --check`.

The website reads the guides from this repository. Register new public pages
in the [site manifest](website/src/lib/docs-manifest.ts) and follow the
[publication guide](website/AGENT.md). Check links and source paths locally,
then verify the rendered site, including its search and Markdown exports.
Run `mise run test:quickstart` when the README example changes.

```sh
python3 scripts/check-doc-style.py --changed
python3 scripts/check-doc-links.py
python3 scripts/check-doc-paths.py
mise run website:check
```
