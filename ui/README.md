# Sparkles web UI

The Sparkles web UI is a SvelteKit 2 and Svelte 5 single-page app for the Sparkles
RDF/SPARQL server. It is built as static files (`build/`) that the Rust server embeds and
serves under `/ui/`, and `/` redirects to `/ui/`. Datasets live at the server root
(`/{ds}/sparql`, `/$/…`), so the UI stays under its own prefix.

[`docs/API.md`](../docs/API.md) defines the HTTP contract.

## Pages

The routes below map the SvelteKit views to the underlying `/$/` and `/{ds}` endpoints. See the [Web UI tour](../docs/visualization/README.md#web-ui-tour) for user workflows.

| Route                                        | Purpose                                                                                                                                                                                                                                      |
| -------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `/ui/query`                                  | CodeMirror 6 SPARQL editor with autocomplete, live linting, saved queries, branch/commit selectors, and Table, Graph, Map, Plan, Raw and Explain views.                                                                                      |
| `/ui/explore?ds=…&iri=…`                     | Resource graph explorer with lazy expansion, vector **Similar** lookups, **Text search** (`&tab=search&q=`), and an ontology **Schema** tab (`&tab=schema`).                                                                                 |
| `/ui/similar?ds=…&index=…&iri=…`             | Nearest-neighbour search via `spk:vectorSearch` from an entity or pasted vector, with k, metric, `ef`, exact toggle and **Open in query editor**.                                                                                            |
| `/ui/browse?ds=…&iri=…`                      | Read-only ontology and thesaurus term reference page over `GET /$/ontology/{ds}/hierarchy` and `term`, reusing components from `src/lib/components/browse`.                                                                                  |
| `/ui/workbench/ontology?ds=…&branch=…&iri=…` | Ontology editor over `/$/ontology/{ds}` with Tree, DL Query, Header and History tabs, dry-run previews and `If-Match` commits; see [Ontology editor](#ontology-editor).                                                                      |
| `/ui/workbench/thesaurus?ds=…&iri=…`         | SKOS thesaurus editor with Tree, History and Validation tabs for concepts and collections, shown in the rail only to callers with write access.                                                                                              |
| `/ui/workbench/mappings?ds=…&name=…`         | Stored mappings with an editor, a run form that previews first, the branch a run writes to, the run history and older versions.                                                                                                              |
| `/ui/datasets`                               | Lists datasets with head commits, recent tasks, dataset creation and typed-name deletion (disabled for `--loc`/`--mem` declared datasets).                                                                                                   |
| `/ui/datasets/{name}`                        | Per-dataset stats, uploads, compaction, reasoning, history, full-text/vector/spatial indexes, backups, clones, SHACL/ShEx validation, branches (`?branch=`), merges and **Settings** (`?tab=settings`) with prefixes and memory maintenance. |
| `/ui/sources`                                | Resource catalog with usage and storage figures, a view by dataset and source tasks. Callers without a catalog grant get the not-found view.                                                                                                 |
| `/ui/sources/{id}`                           | One source with its versions, usage, mirrors, schedule, last check and proposal, and the controls that the record's `access.actions` allow.                                                                                                  |
| `/ui/sources/{id}/versions/{version}`        | One version with its files, digests, pins, licence obligations and the graphs that use it.                                                                                                                                                   |
| `/ui/admin/backups`                          | Dataset admins see backups for their datasets and a limited repository list. Server admins also configure repositories and manage retention policies.                                                                                        |
| `/ui/admin/server`                           | Server version, uptime, endpoints, tasks and server-admin **Models** configuration with locked sources, budgets and write-only API key updates.                                                                                              |
| `/ui/admin/replication?ds=…`                 | Shows a dataset's replication role, lag, last contact and known replicas. Server admins can pause, resume, reseed, promote or demote it after a confirmation.                                                                                |
| `/ui/admin/storage?ds=…`                     | Shows a dataset's disk use, quota, compaction progress, index generations and bytes per branch. Server admins can start a compaction. It does not show tiered segments.                                                                      |
| `/ui/login`                                  | Signs in with a password or the configured OIDC provider.                                                                                                                                                                                    |
| `/ui/admin/tokens`                           | Lists, creates (with scopes and expiry) and revokes the caller's API tokens.                                                                                                                                                                 |
| `/ui/cli/authorize`, `/ui/cli/device`        | Approves or denies `sparkles auth login` requests via browser loopback or device code.                                                                                                                                                       |

## App shell and design system

`routes/+layout.svelte` puts every page except sign-in and CLI approval in one shell:
`TopBar.svelte` across the top, `NavLinks.svelte` in a rail beside the page, and on a
phone a drawer that the top bar's menu button opens. The top bar's `ScopeSearch.svelte`
is the dataset switcher (`DatasetMenu.svelte`) and the launcher's input. `Ctrl+K`,
`Cmd+K` and `/` focus it, Escape gives the focus back, and on a phone it expands over the
bar. `lib/launcher.svelte.ts` keeps the launcher's providers. A page registers one with
`launcher.register({ id, label, order, search })` while it is mounted, and the shell
registers the entity search of `lib/entity-search.ts`. The command palette
adds its commands, pages and saved queries the same way.

`src/app.css` defines the theme tokens. System follows `prefers-color-scheme`. An explicit
light or dark choice sets `data-theme` before first paint. After editing the explicit dark
palette, `node scripts/sync-dark-theme.mjs` regenerates the system dark block.
`src/lib/editor-theme.ts` shares the palette across the SPARQL, Turtle and Manchester editors.
`src/lib/tokens.test.ts` checks token references, palette parity and contrast, including
editor selections, badges, button states, field edges and focus rings.

At 1200 px the rail switches between labels and icons and `--gutter` changes between 24 and
20 px. At 760 px and below the drawer replaces the rail and the gutter drops to 16 px.
Pages share the `--sp-*` spacing, `--ctl-h` and `--ctl-h-sm` control heights, radius and
shadow tokens. `--target-size` sets a 24 px minimum for dense controls such as tree toggles
and grows to 44 px on narrow screens and for coarse pointers. Fixed-height data grids keep
their measured rows. `tests/mock/workbench-themes.spec.ts` exercises theme changes, keyboard
focus and target sizes in the rendered UI.

A workspace's tools are a `.toolbar` with its primary action in
`.toolbar-end`, panels side by side are a `.panel-grid`, headline numbers a `.figures`
list, two to four choices a `.segmented` group, a button's menu a `.dropdown-menu`, and a
button label in `.lbl` goes on a phone while its icon stays. `Modal.svelte` docks as a
bottom sheet at 760 px and below. `node scripts/seed-design.mjs` with `playwright test
--config playwright.design.config.ts rhythm` measures the layout rules. A page head is `.page-head` with `.page-actions` and a `.page-context` row of
`.form-row` controls. Tables are `table.data` in `.table-scroll`, counts are
`.count-badge`, and a list beside its detail is a `.split-view` in a
`.page-container.fill`.

`node scripts/seed-design.mjs` serves realistic data for layout work: the Gene Ontology,
the UNESCO Thesaurus and the demo dataset with stored queries and branches, downloaded
once into `~/.cache/sparkles-ui-seed`. `pnpm design:capture` then shoots every page at
1440, 900 and 390 px in both themes with each page's sideways overflow, and
`pnpm design:check` checks that the GO class tree shows labels.

## Ontology editor

The **Ontology** page shows trees of classes, object, data and annotation properties and
individuals beside the selected entity's frame. The frame lists the entity's annotations,
characteristics and axioms in Manchester syntax, and tabs show its usage and the ontology
header. **Inferred** shows the EL classifier's class tree beside the asserted one. **New**
mints an IRI from the IRI policy, which is kept in localStorage per dataset, **Rename**
runs a SPARQL update over the graph, and **Delete** removes the entity with its axioms.
Every edit opens a preview that runs it as a dry run with `If-Match`, and **Commit** writes
it with the same precondition. **Start session** creates the branch `onto.<user>.<date>`
and edits there. **Undo** and **Redo**, or Ctrl+Z and Ctrl+Shift+Z, revert the page's
commits through `/$/revert/{ds}`, and the change feed reloads the page after another
writer's commit.

## Develop

Building and running the UI locally requires Node 22+ and pnpm. Install dependencies and launch Vite against either the bundled mock backend or a running Sparkles server.

```sh
pnpm install

# Option A: against the bundled mock backend (no Rust needed)
pnpm mock            # http://localhost:3030 — real SPARQL via oxigraph (WASM), fake plans/timings/stats
pnpm dev             # http://localhost:5173/ui/

# Option B: against a real Sparkles server
SPARKLES_API=http://localhost:3030 pnpm dev
```

The Vite dev and preview servers proxy everything outside `/ui/` to `SPARKLES_API`
(default `http://localhost:3030`). That covers the `/$/…` admin API and every `/{ds}/…`
endpoint.

The mock (`mock/server.mjs`) loads a small FOAF-style organisation graph with an OWL
ontology (`mock/data.mjs`) into a `foaf` dataset, plus a tiny `scratch` dataset. It
implements the endpoints most pages use, though not every endpoint in API.md. Queries
and updates are evaluated for real, uploads parse Turtle, N-Triples, N-Quads, TriG and
RDF-XML, reasoning materializes a few RDFS/OWL rules into `urn:x-sparkles:inferred`, and
tasks progress over a couple of seconds. Writes
are committed with receipts. The `foaf` history is seeded, and its oldest commits are no
longer retained. The mock answers `text:query` and `spk:vectorSearch` calls from the call
alone: it understands a subset of the text syntax and ignores the rest of the query.
`foaf` has `ex:embedding` vectors on people and publications. `PORT=4000 pnpm mock`
changes the port, `MOCK_LATENCY=300 pnpm mock` adds latency to every response, and
`MOCK_VECTOR_BUDGET=1000` makes vector searches exceed their budget (507).

`mock/backups.mjs` mocks backup repositories statefully, in memory. There are four
repositories: `local`, `s3-main` from the config file, the read-only `dr-source` with
backups of a `wiki` dataset this server does not have, and the unreachable `minio-lab`.
There are backups of `foaf`, one of them from an older lineage and one whose last verify
failed. There are three policies with run history, stale locks and GC candidates. Backup,
restore, verify, GC and policy tasks queue for two slots, progress over a few seconds and
can be cancelled (`DELETE /$/tasks/{id}`). Restores create or replace mock datasets. A
repository at `/mnt/offline/…`, or the bucket `no-such-bucket`, fails its connection
test, and `/srv/not-a-repo` is `not-a-repository`. `MOCK_ROLE=dataset-admin pnpm mock`
answers `/$/whoami` as a signed-in admin of `foaf` only, which shows the reduced Backups
view.

`mock/geo.mjs` mocks GeoSPARQL. Its `places` dataset holds Paris sights and two cities,
in CRS84, EPSG:4326, GeoJSON, a UTM zone and one malformed literal, with the spatial index
on. The mock answers the index status and `geo-index` tasks (`/$/geo/{ds}`),
`GET /{ds}/geo`, `POST /$/geo/convert` and `spatial:nearbyGeom` queries, which use
distances between centroids.

`mock/world.mjs` holds the `world` dataset, which the README's screenshots of the maps of
relations, the GraphRAG communities, the Pattern pane and the diff graph use. It has an
invented freight company with its head office in Dubai, its offices in twelve cities, five
partner companies, 41 invented people in 30 real cities on six continents and 37 routes
between the cities. `mock/graphrag.mjs` gives it a tree of 25 GraphRAG communities in three
levels, with a report for each and a mix of report statuses. The mock e2e tests do not use
it, so it can change with the screenshots.

`mock/vector.mjs` mocks the vector indexes. `foaf` has the index `embedding` over
`ex:embedding` (8 dimensions, cosine), with an exact threshold of 10 rows so that its
searches take the HNSW path. The mock answers `/$/vector/{ds}` and the create, replace,
drop, rebuild and recall endpoints, and builds run as `vector-index` tasks of a few
seconds. Searches report the plan counters `method` and `exactBecause`. With
`MOCK_ROLE=dataset-admin` the caller can manage the indexes of `foaf` and only read
those of `scratch`.

`mock/branches.mjs` mocks the branches and merges of persistent datasets. `foaf` has a
branch `dev` two commits ahead of `main`. A branch is a copy of its dataset with its own
data and commits, and a request chooses it with `?branch=` or the path form
`/{ds}@{branch}/…`. The mock merges a branch with its upstream in either direction and
reports conflicting cells as the server does. It cannot read past states, so a branch
made at an older commit starts from the current data of its source.

`mock/ontology.mjs` mocks the `/$/ontology/{ds}` routes for the `uni` dataset, a small
university ontology with class, property and individual hierarchies, an equivalent class
that the classifier places Professor under, labels in English and French and one
annotated axiom. It reads axioms from the dataset's triples with a simplified reverse
mapping, writes edits back with their previews, `If-Match` and receipts, parses
functional-style axioms with the `uni:` prefix, classifies by told subsumption and by
definitions that intersect classes and existential restrictions, and answers `/{ds}/changes` as JSON
or server-sent events.

`mock/describe.mjs` mocks the DESCRIBE setting of each dataset (`/$/describe/{ds}`).
It starts at the defaults, and it checks a `PUT` body as the server does.

The maps use MapLibre GL JS over the bundled Natural Earth basemap (`src/lib/basemap/`,
with its source and license). MapLibre loads only when a map opens. The Playwright
configurations run the full Chromium in headless mode (`channel: 'chromium'`), because
the headless shell has no WebGL.

## Check and build

Run type checks, unit tests, end-to-end tests and production builds from `ui/`.

```sh
pnpm check     # svelte-check, must report 0 errors
pnpm test      # Vitest unit tests in src/lib: modules (*.test.ts), mounted components (*.dom.test.ts)
pnpm e2e       # Playwright end-to-end tests (tests/e2e) against a real server, see below
pnpm build     # writes build/ (index.html + /ui/_app/… assets)
pnpm preview   # serves build/ at http://localhost:4173/ui/ with the same proxy
```

### Model tests

The model tests run random sequences of actions against real components and stores. They use
the property tests of [`tear`](https://github.com/anomalyco/tear), which draw each sequence,
shrink a failing one to its shortest form and print a `tpbt2_` token that replays it. The
components are mounted in happy-dom, and the test answers each request at the `fetch`
boundary, late, out of order or with an error.

| Test in `src/lib`                         | What it runs                                                             |
| ----------------------------------------- | ------------------------------------------------------------------------ |
| `auth-consent.svelte.dom.test.ts`         | The caller state, the clone dialog and the withdrawal explorer.          |
| `backups.svelte.dom.test.ts`              | The Backups page and the Backups panel of a dataset, with their dialogs. |
| `branches.svelte.dom.test.ts`             | The Branches panel and its merge dialog.                                 |
| `change-requests-page.svelte.dom.test.ts` | The Change requests page.                                                |
| `bulk-edit.svelte.dom.test.ts`            | The Bulk edits tab of the ontology editor.                               |
| `cli-grants.svelte.dom.test.ts`           | The CLI and device approval pages with their token scopes.               |
| `sources.svelte.dom.test.ts`              | The catalog, source edits, loads, mirrors, fetches, checks and retries.  |
| `token-admin.svelte.dom.test.ts`          | Token scopes, personal and all-owner lists, and revocations.             |
| `compaction.svelte.dom.test.ts`           | Compacting a dataset from the Storage page.                              |
| `async-streams.svelte.dom.test.ts`        | The Ask thread, the change feed, a citation chain and a co-editing room. |
| `query-workbench.svelte.dom.test.ts`      | Query tabs, saved drafts, history, streaming results and cancellation.   |
| `explore-workspace.svelte.dom.test.ts`    | Graph expansion, resource details, schema classes and full-text search.  |

`auth-sim.ts` holds what the tests of privileged pages share, which is a server that changes
its caller and holds its answers, and the actions on both. An action that needs a grant takes
a lease from `auth.lease()`, and passes its `beforeSend` to the request. The lease ends when
the caller is read again or loses the grant, so nothing is sent for another caller. The lease
does not know the view that asked for it. An action that has to end with its page, its dialog
or its dataset passes a `goesOn` predicate that says so, and the lease ends once that is
false. The leases that a component takes from `viewLeases()` also end when the component is
destroyed, and the component still passes the predicate for its dialog. `endWithCaller()`
closes a dialog with the caller who opened it.

A view that reads again for each confirmed caller follows `auth.reader`. A refused read has
the caller read again, and when that keeps confirming the same caller, `auth.reader` stays
null for longer after each refusal, so a view does not repeat a refused read without a pause.

```sh
PBT_REPLAY=tpbt2_… pnpm vitest run --project dom -t '<test name>'   # replay one failure
PBT_SEED=1 PBT_MAX_RUNS=1000 pnpm vitest run --project dom          # a longer search
```

The suite draws the same sequences in every run, because the test fixes the seed.
`PBT_SEED` draws others, and `PBT_REPLAY` replays a single one.

`src/lib/bundle-consent.svelte.dom.test.ts` does the same for the bundle dialog and the source
catalog behind it. Its sequences come from its own numbered seeds, and a failure names the
seed and the steps that led to it.

Rules that hold for one input without any history belong in an ordinary unit test, and
layout, focus and browser behaviour belong in the Playwright tests.

## Background requests

Every periodic refresh goes through `poll()` in `src/lib/poll.ts`, so the whole UI follows
one policy. A poller runs only while the page is visible. When the page is hidden it stops
requesting anything, and when the page is shown again it refreshes at once if a run fell
due in the meantime. A panel that passes its element polls only while that element is on
screen, so the panels far down the dataset page stay quiet until the user scrolls to them.

The UI polls only data that can change without it: task progress, index builds, planned
reasoning runs, write-validation counters, readiness and metrics, the dataset list and the
connection status. Data that changes only through the UI, such as repositories and
policies, is reloaded after the user's own actions and when a task finishes. Pollers run
fast while something is in progress and back off while nothing changes. The task list
polls every second while a task runs and slows down to once a minute when none does.

Each endpoint has one poller. All task lists and the pages that wait for tasks share the
one in `src/lib/tasks.svelte.ts`, and the pages that need only the settled parts of
`/$/server` share one cached request. The clocks that update relative times ("2 min ago")
run locally and make no requests.

A request that gets 401 reloads the caller before it opens the sign-in page. The sign-in
page then sees an expired session as signed out, and does not send the user straight back
to the page that got the 401.

## Formatting in the browser

In the query editor and the shapes editor, Format runs the formatter in the browser when
the build has its WebAssembly module, and calls `POST /$/format` otherwise. The module is
optional. `mise run ui:wasm`, run from the repository root, builds
`crates/sparkles-fmt-wasm` into `src/lib/wasm/` (git-ignored) with
`scripts/build-fmt-wasm.sh`. That script needs the `wasm32-unknown-unknown` target, which
`rust-toolchain.toml` lists, and the wasm-bindgen CLI at the version in `Cargo.lock`,
which the task installs. Once the module exists, `mise run ui:build` rebuilds it whenever
the formatter changes. Delete the directory to build without it. The Nix `sparkles-ui`
package always builds it in (`nix/fmt-wasm.nix`).

`lib/fmt-wasm.ts` loads the module the first time something is formatted. The module is a
hashed asset under `/ui/_app/immutable/`, served compressed (about 330 KB with brotli).
It takes the endpoint's JSON and answers in the same shape, errors included, so the pages
handle both paths the same way. If the module does not load, or fails while running, the
request goes to the endpoint. The pages' Content Security Policy includes
`'wasm-unsafe-eval'` for it. `VITE_FMT_WASM=off` leaves the module out of a build or of
`vite dev`. The mock tests below set it, so that the mock's stand-in formatter answers.

Linting goes through the same module and the same fallback. The query editor lints SPARQL,
and the shapes editor on a dataset's page lints its Turtle or SHACLC shapes, including the
SPARQL in `sh:select` and the other query literals, through the module's `lint` export or
`POST /$/lint`. Both mark the findings and count them next to the Format button.

The query page's Pattern pane (spec U08) reads a query's pattern from the same module's
`pattern` export, and it has no server fallback. `VITE_FMT_WASM=off` therefore leaves the
module in for the pane when it was built, and `VITE_PATTERN_WASM=off` takes it out too.
The mock tests of the pane need the module, so `mise run ui:e2e:mock` builds it first.
`ui/src/lib/pattern-fixtures.json` holds the module's answers for the unit tests of
`lib/pattern.ts`, so they run without the module. `cargo test -p sparkles-fmt-wasm` fails
when it is stale, and `SPARKLES_FMT_BLESS=1` rewrites it.

## End-to-end tests

`tests/e2e` holds Playwright smoke tests of the UI against a real `sparkles serve`.
`global-setup.ts` starts `../target/debug/sparkles` (or `$SPARKLES_BIN`) twice on
kernel-assigned loopback ports, each with a temporary data directory. The first server has an auth
configuration with a user `alice`, who has a password, and a static server-admin API
token. The setup loads a small dataset (`data.ts`) into it in two commits, enables
full-text search and signs `alice` in. The dataset has labels, comments for full-text
search and `spk:vector` embeddings for Similar. The second server runs without auth, as
the default `sparkles serve` does, with a backup configuration that lets its API register
repositories under a temporary directory, a settings file (`--settings`) that also locks
a model provider's endpoint, a model configuration (`--model-config`) with a declared
key, and an in-memory dataset it declares (`--mem`). The teardown stops both servers and deletes
the directories. `SPARKLES_E2E_KEEP=1` keeps them, with `server.log`. Unset
`SPARKLES_E2E_PORT` or set it to zero for two kernel-assigned ports. A positive value N
runs the two servers on ports N and N + 1. A debug binary
reads `build/` from disk, so run `pnpm build` first. The tests cover signing in with a
password, a token minted on the tokens page that calls the API but cannot sign in to the
UI, the query page, Explore, Similar, text search and the dataset history. Against the
server without auth, they cover the UI's writes and its refusal of other sites' requests,
backups and restores, formatting through the endpoint and in the browser, the SHACL and
ShEx panels, and the GeoSPARQL map views. There they also make a branch in the Branches
panel, update it through the query page, merge it with the Merge button and find the
merge commit in History, and they check that a merge with conflicts merges nothing. `settings.spec.ts`
covers the Settings tab with its declared and locked fields, a save and its reset, a save that
another client's change made stale, a refused change of a locked field, the display of a
runtime value that overrides the server config with **Use server config for all**, a
consolidation run, the read-only tab of a user without admin, and the disabled delete of
a declared dataset. `models.spec.ts` covers the server page's Models section with a
locked endpoint, a budget that overrides the server config, a provider added and
removed, keys replaced and removed without the key reaching the page or an API answer,
and a section that users without `server-admin` do not see. `prefixes.spec.ts` covers
the Prefixes section with declared, locked and shadowing prefixes, adding, editing,
deleting and resetting them, and the query editor completing a declared prefix with
its `PREFIX` line. `ontology.spec.ts` loads an ontology into a dataset of its own on the
server without auth, reads the trees, a frame and the inferred class tree, then on a
session branch creates a class, labels it, undoes the label and deletes the class, and
checks that main and the branch keep every other triple.

`@playwright/test` is pinned to the version of the flake's `playwright-driver`, and the
dev shell provides that version's Chromium (`PLAYWRIGHT_BROWSERS_PATH`). Without Nix,
`pnpm exec playwright install chromium` downloads one. `mise run ui:e2e` does all of
this.

On Linux, the flake check `ui-e2e` (`nix/ui-e2e.nix`) runs the same tests hermetically in
the build sandbox. It is part of `nix flake check`; to run it alone, use
`nix build .#checks.x86_64-linux.ui-e2e -L`. In the sandbox, `SPARKLES_BIN` is the flake's
`sparkles` package, a release build that embeds the UI, so no `build/` is needed. The
dependencies come from the `sparkles-ui` package's pnpm store, which has the same hash and
is refreshed with it when the lockfile changes. Chromium comes from nixpkgs'
`playwright-driver`, with a fontconfig that lists DejaVu, because the sandbox has no
system fonts. With `CI` set, as in the sandbox, a failed test is retried once and reported
as flaky, and `test.only` fails the run.

`tests/mock` tests the pages against the mock instead, for states that are hard to reach
on a real server, such as unreachable repositories, failed verifies and slow tasks.
`pnpm e2e:mock` (or `mise run ui:e2e:mock`) uses `playwright.mock.config.ts`. It starts
`mock/server.mjs` and `vite dev` on free ports (`MOCK_E2E_PORT` and the port after it)
and runs the tests in order in one worker, because they share the mock's state. The
Backups tests cover:

- the backup table and the details drawer;
- adding a repository, with a failing and then a passing connection test;
- backing up from the dataset page and restoring into a new dataset;
- replacing a dataset (lost commits, typed name, identity);
- the policy editor's schedule preview, name template and retention sentence;
- a GC dry run, then a real run;
- cancelling a task from Activity.

`geo.spec.ts` covers the Map tab, the explorer's Nearby and the Spatial index panel
against the mock's `places`. `vector.spec.ts` covers the vector index cards (recall,
create, edit, rebuild and drop) and the Similar page from an entity and from a pasted
vector. `ontology.spec.ts` covers the ontology editor on `uni`: the trees, a frame, the usage
view, the header and the inferred class tree, then a session branch with a new class, undo and
redo, a French label, an annotation of an axiom, a superclass in functional-style syntax,
a rename and a delete, and finally a stale edit refused with `412` and the refresh after
another writer's commit. `branches.spec.ts` covers the branch menu and the `?branch=` it keeps in the URL,
the Branches panel, merges with and without conflicts, and merge commits in History. The
other mock tests cover cloning, CSV uploads, stored queries, the linter and the formatter
in the editors, and the polling policy.

`phone.spec.ts`, in both suites, opens the pages at a phone's width (320 CSS pixels, the
iPhone SE's viewport and touch, in Chromium): every route, each result view, the
explorer's tabs, and the dialogs and menus (the mock suite). It fails when the page, the
layout's `main` or an open dialog scrolls sideways, and names the elements that stick out
of the screen. Wide content such as tables, code and plans must scroll inside its own
container instead. `tests/phone.ts` holds the check. `shell.spec.ts`, also in both suites,
covers the app shell: the search and its keys, the rail at 1440 and 900 px, the phone's
expanding search and drawer at 390 px, keyboard focus, and no sideways scroll on any page
at the three widths.

## Serving from the Rust server

- Serve `ui/build/` at `/ui/`. Unknown paths under `/ui/` must fall back to
  `build/index.html` for SPA routing (for example `/ui/datasets/foaf`).
- Redirect `/` to `/ui/`.
- Everything under `/ui/_app/immutable/` is content-hashed and can be cached forever.

## Layout

```
src/
  app.css                  design tokens (light/dark), shared controls, panels and page layout
  lib/launcher.svelte.ts   the top bar's launcher: open state, keys, provider registry
  lib/entity-search.ts     the entity search client and the launcher's entity provider
  lib/shell.ts             the rail's pages and their links
  lib/api.ts               typed client for docs/API.md
  lib/app.svelte.ts        global state: datasets, current dataset, prefixes, theme, ping, toasts
  lib/fmt-wasm.ts          formatting in the browser (the WebAssembly formatter) or through /$/format
  lib/rdf.ts               prefix shortening, term formatting, query-kind/update detection, PREFIX insertion
  lib/sparql-lang.ts       CodeMirror SPARQL tokenizer, highlighting, completion, error-line decoration
  lib/explore.ts           SPARQL used by Explore; the schema browser's model
  lib/commits.ts           commit and receipt formatting, history paging
  lib/branches.ts          branch targets (`name@branch`) in requests, branch and merge text
  lib/poll.ts              the polling helper: visible pages only, on-screen panels, backoff
  lib/tasks.svelte.ts      the one shared poller of /$/tasks, and task-finished callbacks
  lib/backups.ts           typed client for backup repositories, backups, policies, task cancel
  lib/backups-format.ts    dedup ratios, retention sentences, name templates, globs, presets
  lib/textsearch.ts        text:query building and escaping, hits, error hints
  lib/vectors.ts           spk:vectorSearch building, vector literals, scores
  lib/settings.ts          layered settings: the client of /$/settings, sources, locks, merge patches
  lib/models-settings.ts   the Models section: the models kind's form, providers, write-only keys
  lib/prefixes-settings.ts the Prefixes section: rows, sources, name and IRI checks, patches
  lib/maintenance.ts       memory consolidation and retention: status, Run now, outcomes
  lib/graph.ts             triples → Cytoscape elements
  lib/components/          SparqlEditor, ResultTable, GraphView, PlanView, ClassTree, TaskList, Modal, …
  routes/                  query, explore, similar, datasets, datasets/[name], backups, server, login, tokens, cli
mock/                      dev-only mock backend
```
