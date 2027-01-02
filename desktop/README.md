# Sparkles desktop

Sparkles opens the [SvelteKit workbench](../ui/README.md) in a Tauri v2 window.
Opening an empty local workspace creates a persistent `main` dataset.
Local workspaces require no login.

Desktop opens `startupInstance`, then `defaultInstance`, then its own workspace.
Direct startup ignores `SPARKLES_SERVER`. The [CLI launcher](../docs/USAGE.md#workbench-launch)
passes a selection through a private channel and waits for the new window,
including when Desktop is running. A single store opens as `main` in a temporary
catalog and keeps its normal writer lock until shutdown.

## Updates

Update checks start off. In a standalone release with an update key, choose
**Help → Enable Update Checks at Startup** to check GitHub now and on each
launch. **Check for Updates** checks again. **Disable Update Checks** cancels
an active check and removes the `update-checks-v1` consent file. The choice
applies to the whole application. Windows from either storage layout share
the file, which stays in the native application config directory.
**Reset Config** keeps it. Setting `SPARKLES_AIR_GAPPED=1` or
`SPARKLES_DESKTOP_AIR_GAPPED=1` before launch suppresses all updater traffic
even with saved consent. Unset the variable to restore the saved choice.

Desktop verifies the signed release manifest before offering a newer version.
**Install and Restart** downloads and verifies the package, checks each
window for pending work, closes the workspaces and starts installation.
**Later** leaves the installed version in place. Startup checks fail quietly
when offline. A manual check reports connection and verification failures.

Homebrew Cask and Debian installations show the upgrade command in **Help**
and leave installation to the package manager. Nix store installations have
no updater controls. None of these installations contact the update service.

Homebrew detection applies to the running app. Desktop looks for a
`Caskroom/sparkles` link that resolves to this bundle, or for the quarantine
attribute that Homebrew sets on its downloads. It searches the standard
prefixes, `~/homebrew`, the `HOMEBREW_PREFIX` and `HOMEBREW_CASKROOM`
variables, and the prefix of any `bin/brew` path in the shell startup files
under the home directory. A separate copy from the DMG keeps its own updates
even when a cask is installed. If Desktop cannot read a Caskroom it finds,
updates stay off.

The cask removes the quarantine attribute after installation, since macOS
refuses to open a quarantined app that is not notarized. Detection of a new
installation therefore rests on the Caskroom link. A cask in a custom prefix
that no startup file names looks like a DMG copy.

## Remote instances

The top bar lists configured instances. Selecting one opens a fresh window
and leaves other windows on their current targets. Remote windows run bundled
workbench code. A local transport streams requests to the selected deployment,
blocks redirects and omits browser cookies and private window credentials.
Native file imports require a local workspace.

Use **File → Sign In to Remote Instance** for browser authorization, or
`sparkles auth login --device --server @NAME` for device login. Desktop uses
the [saved login](../docs/USAGE.md#saved-logins) for the full deployment URL.
Only the native transport reads the token. Each window keeps its original
login. After replacement or logout, Desktop cancels pending requests, closes
active streams and WebSockets, and refuses new requests from that window.
Choose **File → New Window** to refresh the account and permissions. Check
the current revision before submitting a write again.

## Storage layout

Explicit `--config PATH` arguments take precedence over `SPARKLES_CONFIG`.
Quit Desktop before starting it with a different configuration.
Without either setting Desktop uses the CLI's
[configuration search](../docs/reference/configuration.md#named-instances).
If distinct files exist, set `SPARKLES_CONFIG` to choose one. Discovery leaves
the files in place and creates no configuration.

The native layout keeps `recent.json` in the application config directory and
`workspace` in the application data directory for `io.github.kclejeune.sparkles`.
On macOS both directories are under `~/Library/Application Support`. An existing
installation keeps these paths unless the selected layout changes.

An implicit configuration found only under XDG selects XDG even on the first
macOS launch. The root's `storage.layout` can select `native` or `xdg` without
moving the document. XDG uses `$XDG_CONFIG_HOME/sparkles/recent.json` and
`$XDG_DATA_HOME/sparkles/workspace`. Empty or unset variables default to
`~/.config` and `~/.local/share` respectively. Overrides must be absolute.

If the other layout contains workspace data, Desktop shows both workspace
and history paths. Choose which pair to open or cancel startup. The choice
applies to this launch. Desktop never copies or merges the directories.

## Working with data

**File → Open Data Directory** opens a Sparkles server data directory in a new
window. Select the parent of `databases`. Sparkles initializes an empty folder
and keeps the ten most recent paths in `recent.json` in the app config directory.
**New Window** shares the current workspace. Closing its last window releases
the catalog lock. If a verified local server holds the lock, **Connect to
running local server** opens a remote window with that server's normal login.
An unknown owner leaves the directory busy.

Select a dataset, then use **File → Open RDF or Ontology File**, drop files on
the window, or open them with Sparkles from the operating system. The confirmation
names the destination dataset. Each file appends to its main branch in a separate
Graph Store request, and named graphs in dataset formats are preserved.
An error stops the batch and leaves earlier commits intact.

| Format | Extensions |
|---|---|
| Turtle and N3, which is read as Turtle | `.ttl`, `.n3` |
| TriG, N-Triples and N-Quads | `.trig`, `.nt`, `.nq` |
| RDF/XML | `.rdf`, `.owl`, `.xml` |
| JSON-LD and RDF/JSON | `.jsonld`, `.rj` |
| OWL 2 functional-style syntax | `.ofn` |
| TriX | `.trix` |
| RDF Thrift and RDF Protobuf | `.rt`, `.trdf`, `.rpb`, `.pbrdf` |

Each format can carry one compression extension, which is `.gz`, `.xz`, `.bz2`,
`.zst`, `.br` or `.lz4`, as in `go.owl.gz`. The picker also lists other
compressed files because its filter checks only the last extension. Importing one
without an RDF extension such as `notes.txt.gz` reports an unsupported file. The
operating system associates Sparkles with the RDF extensions except `.xml`, and
with no compressed files. CSV and TSV tables and RDF Patches are imported through
the dataset page's upload form.

## Local recovery

Open **Server** and find **Danger Zone** below the settings panels.
These actions require a writable managed workspace that Desktop created.
Existing directories without an ownership record, registered directories,
temporary stores and connections to another process have no recovery controls.
Desktop refuses links, shared files, mounted datasets, overlapping paths and
contents it cannot identify. Model providers, secrets, backup repositories and
other server settings saved in the workspace are such contents, so both actions
are unavailable once a workspace holds them.

**Reset Config** clears local preferences and recent history for the active
layout and opens the local workspace chooser. It keeps datasets, logins,
server policy, shared definitions, includes and other layouts. Only a
Desktop-created root that selects this local instance can lose its
`startupInstance`. An external startup selection applies again on the
next launch.

**Wipe Data** removes every dataset, index and revision in this catalog.
Desktop reopens the same directory with one empty persistent `main`.
Configuration, credentials, other workspaces, source files and backups
remain intact. Recovery requires a backup. Removing files does not
guarantee physical erasure.

Check the paths, datasets and windows in the preview. Choose **Continue**
and type `RESET CONFIG NAME` or `WIPE DATA NAME` exactly, replacing `NAME`
with the instance name or `desktop` for the unnamed workspace. The confirmation
expires after one minute. Save outstanding work and close direct store
writers before starting. Both actions end CLI sharing.

If an interruption leaves a recovery file, reopen the same managed workspace
in Desktop. Before commit, Desktop puts staged files back. After commit, it
finishes removal. If recovery reports an unexpected identity or version,
preserve the directory and recovery files for inspection.

## Sharing a workspace

Sharing starts off. Select a named embedded instance or the default Desktop
workspace and choose **File → Share Workspace with CLI**. Check the directory
in the confirmation dialog. Other programs running under the same account can
then read and write every dataset in that catalog through
[`@desktop/NAME`](../docs/USAGE.md#running-local-owners). A temporary store and
a remote window cannot grant access.

All windows on one catalog share the choice. **File → Revoke CLI Access**
ends it immediately. Sharing also ends after 24 hours, on last close or on
exit. Expiry closes live queries and other active transfers. Sharing the
workspace again requires fresh consent.

If another Desktop process holds the catalog and has enabled sharing,
**Connect to running local server** opens a data-only window. The window
and the CLI use the same short-lived capabilities. Neither can save files
through the native bridge, reset or wipe the workspace, or change server
settings.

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
mise run ui:wasm ::: ui:build
cd desktop/src-tauri
mbx check --locked
mbx test --locked
node --test ../tests/*.test.mjs
```

The bundles appear in `desktop/src-tauri/target/release/bundle`. The desktop
workflow uploads an app archive and DMG on macOS, AppImage and Debian package
on Linux, and MSI and NSIS installers on Windows. On publication of a stable
release, the workflow embeds the repository variable `TAURI_SIGNING_PUBLIC_KEY`
from the Tauri signer public key file. The protected `server-release` job
uses the matching `TAURI_SIGNING_PRIVATE_KEY` secret and optional
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Without either key the workflow skips
update publication and still distributes the ordinary installers.

The signing job verifies each signature and its signed version against the
public key.
It publishes the macOS app as an additional `.app.tar.gz` for DMG installs
and references the existing AppImage, MSI and NSIS assets. It attaches
`latest.json.sig` before `latest.json`. Rerunning a failed job withdraws any
earlier manifest, keeps a matching app archive and replaces the signature and
manifest together. These updater signatures are separate from Apple Developer
ID signing and notarization.

The icons come from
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
which sees a local user. The token stays in memory. Embedded workspaces need
no saved credential or server child process. Workbench preferences in browser
storage are scoped to the temporary origin and may reset on relaunch.

The private `/_desktop/v1/` routes require a capability for the current
window and view generation. Closing a window revokes its access. The native
save dialog chooses the destination. The switcher reads sanitized choices
through `GET instances` and submits an instance name through `POST connect`.
These routes exist only in Desktop.

Desktop mode is for trusted, single-user data directories. It does not load a
server deployment's access policy.

## Included features

Local workspaces run the features of `sparkles serve`, and every page of the
workbench sidebar works in Desktop.

- Queries can use SPARQL, Cypher and GraphQL. Text search includes the
  `ja-dict`, `ko-dict` and `zh-dict` analyzers, and GeoSPARQL includes the EPSG
  registry.
- The modeling pages cover ontology editing, reasoning, SHACL, ShEx and
  formatting, and mappings can read SQLite and Parquet files.
- Ask, agent memory and GraphRAG are available, and ingestion accepts text, PDF
  and Office documents.
- Administration covers backups with their policies, jobs, watches,
  notifications, the source catalog and the saved server settings.

Desktop creates unencrypted backups. An encrypted repository needs a
[backup configuration file](../docs/USAGE.md#encrypted-repositories) from the
operator of a server, and Desktop has no setting to load one. Roadmap
[item 746](../docs/ROADMAP-DETAILS.md#graph-interaction-ui) tracks that support.

Ask and GraphRAG need a model provider. Add one under **Admin → Server**, and
then enable the assistant in the settings of the dataset. Providers, their
keys, backup repositories and policies are stored in the workspace as they are
on a server, and the same directory can be opened with `sparkles serve`.
While a workspace is open, Desktop runs the schedules stored in it, including
backup policies and notifications. If Desktop cannot read the saved server
settings, it opens the datasets and locks the configuration.

Japanese, Korean and Chinese dictionaries come from the `text-dicts` directory
of the first open workspace that has one, or from `SPARKLES_TEXT_DICTS`. The
CLI [installs them](../docs/USAGE.md#build-and-inspect-search-indexes).

Requests to model providers and other services follow the server's default
outbound policy, which refuses private and loopback addresses. A model server
on the same computer, such as Ollama, therefore needs `sparkles serve` with
`--outbound-allow-private` and a [remote window](#remote-instances).

All open workspaces share one process, and each one uses only its own model
providers and keys. A vector index that names a provider which its workspace
does not define reports an error and sends no text.

Closing the last window of a workspace, or quitting, cancels its running
ingestion and memory maintenance tasks. An ingestion that waits for the
confirmation of its estimate is cancelled too and has to be started again.

The build leaves out the following features on purpose.

| Feature | Reason |
|---|---|
| Local embedding models (`embed-local`) | The inference runtime is large and depends on the processor. Vector indexes can use a remote provider. |
| OCR of scanned PDF files (`pdf-ocr`) | It needs PDFium, ONNX Runtime and model files that the installers do not carry. |
| The `/mcp` endpoint for external agents | The workspace port and token are private and change at each launch. `sparkles ai mcp` and `sparkles serve` provide it. |
| Git sync | It needs a repository directory that the operator of a server assigns. |
| Bolt, TLS, PKCS#11 and OpenTelemetry | They serve network deployments, and the workspace listens on loopback only. |
| The mimalloc allocator | WebKit shares the process. |

## Linux graphics

Explore and Spatial need WebGL2. With the app closed, run
`SPARKLES_DESKTOP_SMOKE=1 mise run desktop:dev --no-watch` for a debug check.
The app waits for the workbench to select a dataset, clears a WebGL2 canvas,
reads back a pixel and exits. A successful run prints `Sparkles desktop smoke: true`.

On Wayland systems with an NVIDIA driver, a blank window can indicate a DMA-BUF
renderer issue. Try launching just this app with
`WEBKIT_DISABLE_DMABUF_RENDERER=1 mise run desktop:dev`. If necessary,
`GDK_BACKEND=x11` selects XWayland. Recheck WebGL2 after either change.
