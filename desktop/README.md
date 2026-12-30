# Sparkles desktop

Sparkles opens the [SvelteKit workbench](../ui/README.md) in a Tauri v2 window.
The first launch creates a persistent `main` dataset under `workspace` in the OS
application data directory for `io.github.kclejeune.sparkles`. No login is required.

The [CLI instance list](../docs/USAGE.md#named-instances) records a startup
selection for clients. Desktop still opens its own workspace. Close a window
that holds a catalog before opening that catalog directly from the CLI.

## Working with data

**File → Open Data Directory** opens a Sparkles server data directory in a new
window. Select the parent of `databases`. Sparkles initializes an empty folder
and keeps the ten most recent paths in `recent.json` in the app config directory.
**New Window** shares the current workspace. Closing its last window releases
the catalog lock. A directory already in use by a separate server must be closed
there first.

Select a dataset, then use **File → Open RDF or Ontology File**, drop files on
the window, or open them with Sparkles from the operating system. The confirmation
names the destination dataset. Each file appends to its main branch in a separate
Graph Store request. Named graphs survive TriG and N-Quads imports. The picker
accepts Turtle, TriG, N-Triples, N-Quads, JSON-LD and RDF/XML in `.rdf` or `.owl` files.
An error stops the batch and leaves earlier commits intact.

## Development

The [repository toolchain](../docs/DEVELOPMENT.md#building-from-source) supplies
Rust, Boxington, Node and pnpm. macOS needs Xcode command line tools. Windows
needs the Visual Studio C++ build tools and WebView2. On Ubuntu 24.04 install
the native packages listed in the [desktop workflow](../.github/workflows/desktop.yml).
A Nix development shell on Linux can provide the same headers.

```sh
nix-shell -p pkg-config webkitgtk_4_1 gtk3 dbus librsvg xz
export LD_LIBRARY_PATH="$(nix eval --raw nixpkgs#xz.out.outPath)/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
```

The library path makes `liblzma` available to the native Tauri CLI on NixOS.
Run the following commands at the repository root. Both tasks install the locked
dependencies and build the visual query builder and formatter WebAssembly module
before Tauri bundles the workbench.

```sh
mise run desktop:dev
mise run desktop:build
```

The standalone Cargo workspace in `desktop/src-tauri` keeps Tauri, GTK and
WebKitGTK out of the headless workspace. To check the desktop crate alone,
build the UI first so the Tauri asset compiler can embed it.

```sh
mise run ui:wasm ui:build
cd desktop/src-tauri
mbx check --locked
mbx test --locked
node --test ../tests/initialize.test.mjs
```

The bundles appear in `desktop/src-tauri/target/release/bundle`. The desktop
workflow uploads an app archive and DMG on macOS, AppImage and Debian package
on Linux, and MSI and NSIS installers on Windows. It does not publish releases
or configure signing or notarization. The icons come from
[the workbench favicon](../ui/static/favicon.svg). Regenerate the icons with the
following command. Keep the files listed in the bundle configuration and `icon.png`.

```sh
pnpm -C desktop exec tauri icon ../ui/static/favicon.svg
```

## Local session

Each open directory has its own in-process Sparkles runtime on an ephemeral
`127.0.0.1` port. Only the compiled assets under `/ui/` are public. The WebView
adds a random 256-bit bearer token to same-origin requests and offers it in the
live-query WebSocket handshake. The server strips it before routing to Sparkles,
which sees a local user. The token stays in memory. There is no saved credential
or server child process. Workbench preferences in browser storage are scoped to
the temporary origin and may reset on relaunch.

Desktop mode is for trusted, single-user data directories. It does not load a
server deployment's access policy. The desktop build includes ontology editing,
reasoning, SHACL, ShEx, text search, geography, formatting and GraphQL. Features
such as MCP and local embedding models are outside this build.

## Linux graphics

Explore and Spatial need WebGL2. With the app closed, run
`SPARKLES_DESKTOP_SMOKE=1 mise run desktop:dev --no-watch` for a debug check.
The app waits for the workbench to select a dataset, clears a WebGL2 canvas,
reads back a pixel and exits. A successful run prints `Sparkles desktop smoke: true`.

On Wayland systems with an NVIDIA driver, a blank window can indicate a DMA-BUF
renderer issue. Try launching just this app with
`WEBKIT_DISABLE_DMABUF_RENDERER=1 mise run desktop:dev`. If necessary,
`GDK_BACKEND=x11` selects XWayland. Recheck WebGL2 after either change.
