# Named instances across the CLI, web workbench and Desktop

A developer can have a local catalog and two servers that all contain a dataset
called `books`. Choosing the wrong server can turn a test update into a production
write. Sparkles should show the instance, environment and dataset together and
resolve the same name to the same target in each client. Choosing a target grants
no rights on it.

This design extends [version 1](../../reference/configuration.md#unified-configuration-and-file-schemas)
and the [U13 application contract](../U13-desktop-application/SPEC.md#application-contract).
It leaves the store format, query semantics, server access policy and installer
decisions unchanged.

## Configuration and selection

### One document model

The following root loads a second document relative to its own directory.
Both files use the existing loader. A JSONC root can include YAML and vice versa.

```jsonc
{
  "$schema": "./sparkles.schema.json",
  "version": 1,
  "include": ["team.yaml"],
  "storage": { "layout": "native" },
  "defaultInstance": "test",
  "startupInstance": "desk",
  "instances": {
    "desk": {
      "kind": "embedded",
      "environment": "local",
      "storage": { "layout": "xdg" },
      "dataset": "main"
    }
  }
}
```

```yaml
version: 1
instances:
  test:
    kind: remote
    url: https://test.example.org/graphs
    environment: staging
    dataset: books
  live:
    kind: remote
    url: https://graphs.example.org
    environment: prod
```

The new optional fields belong to the existing closed `Deployment` type.
The runtime owns their shared types and validation. The CLI derives them into
the same JSON Schema. The existing `connections` section still describes source
connections such as SQLite. Dataset storage, server data paths, domain ownership,
field pins and the deprecated lock spelling retain their meanings. A client reads
the instance fields without executing a deployment, opening its stores or loading
its server secrets. A server never starts extra listeners or opens client workspaces
from this list.

| Field | Scope | Contract |
|---|---|---|
| `instances` | Root | Names match `[a-z][a-z0-9_-]{0,62}`. Reserve `self` and `desktop` and require one kind per entry. |
| `kind: embedded` | Instance | An optional `dataDir` selects the catalog directory above `databases`. Omission selects a managed workspace. Reject URLs. |
| `kind: remote` | Instance | Require a deployment base URL with an explicit HTTP or HTTPS scheme. Reject data directories even on loopback. |
| `environment` | Instance | Require `local`, `staging` or `prod`. Embedded entries require `local`. A badge grants no rights. |
| `dataset` | Instance | An optional unqualified dataset name supplies a selection when a command needs one. It never creates a missing dataset. |
| `storage.layout` | Root or instance | Accept `native` or `xdg`. The instance wins for its own local state. |
| `defaultInstance` | Root | The name supplies the CLI default where implicit targets are allowed. It also supplies the launch default when startup has no selection. |
| `startupInstance` | Root | The name selects the initial Desktop window or CLI launch. It cannot redirect a browser visiting a deployment. |
| `web` | Root | An optional object describes the current deployment's badge and the remote names it publishes to the browser. |

Reject nulls, unknown members, malformed references, inline credentials, URL
userinfo, queries, fragments and ambiguous path encodings. Normalize the host,
port and trailing slash with the Rust client's rules. Preserve the deployment
path. Require HTTPS outside loopback unless the CLI explicitly allows HTTP for
that invocation. Never persist this exception or apply it to the workbench.
Diagnostics identify the field and file without quoting a rejected secret.

### Composition and edits

Keep `Documents::read` and its version check, optional string `$schema`, duplicate
key checks, YAML restrictions, relative includes, cycle detection and file and
depth bounds. The schema hint triggers no fetch. Repeatable roots and includes
still reject overlapping top-level fields with one narrow exception. Union
`instances` by name, recording each entry's source file. Reject a repeated name
even when the definitions match. Never splice a URL from one file into an
entry from another. Validate references after the union. Resolve relative
workspace paths against their defining file. Report both origins on conflicts.

Expose the result and its field origins in effective output. Offline checks
need no network, keychain or running Desktop. Exclude runtime session material
from inspection, exports, watched inputs and backups. Old documents keep their
existing behaviour. Upgrade all readers before deploying new fields because
older strict readers reject them.

```sh
sparkles instance add desk --embedded --environment local --layout xdg --dataset main
sparkles instance add archive --data-dir /data/archive --environment local
sparkles instance add test --server https://test.example.org/graphs --environment staging --dataset books
sparkles instance list --format json
sparkles instance set-default test
sparkles instance set-startup desk
sparkles instance set-default --clear
sparkles instance remove test
```

Each add takes one target form. The first creates a managed definition without
opening a catalog. The second registers an existing directory. The third takes
a literal base URL. All accept an optional dataset and layout. Listing defaults
to text and reports kind, sanitized target, badge, origin and both selections.
Setting either selection accepts a name or a clear operation. Refuse duplicate
adds and removal while any selection or published list references the name.
Removal never deletes data or logs out a shared account.

Mutations edit only the chosen root. A missing implicit root starts as a private
version 1 document. For multiple roots, require `--edit-root PATH` naming one
of the loaded roots. A read with repeated `--config` uses the same composition
rules as serve. Refuse read-only, linked or included definitions and identify their owner.
Preserve unrelated fields, comments and syntax with a source edit or refuse
before writing if a lossless edit is impossible. Lock the edit, recheck input
identities and contents, validate the complete candidate, then sync and atomically
replace the root through a private sibling file. Reject a concurrent change.
A failed edit leaves the previous document usable.

### Target precedence

```sh
sparkles --profile test query 'ASK {}'
sparkles query --server @test --dataset books 'ASK {}'
sparkles --profile desk query --profile owl-rl --reasoning demand 'ASK {}'
sparkles auth login --server @test
sparkles ui --profile desk
sparkles ui --browser --server @test
sparkles ui --desktop --store /data/one-store
```

Parse the root profile before the command. Offer the same option after the
command where the option is free. The existing command-local `--profile` for query reasoning,
inference and ontology tools keeps its meaning. The server spelling `@NAME`
selects a remote by name wherever the server option selects a Sparkles target.
A bare hostname, host and port or URL keeps its old interpretation. Never try
DNS for an unknown name. Reject embedded entries in server-only positions.

1. Resolve one explicit selector. Conflicting selectors fail before opening
   credentials or stores. Existing explicit store, input, endpoint, offline and
   catalog modes bypass all ambient target selection.
2. Where a command accepts an ambient server, use `SPARKLES_SERVER` before
   the configured default. Consult the saved login default only in commands
   that already do so. Preserve the original fallback when no instance applies.
   A health probe retains its probe default. An explicit-only mapping operation
   still requires a target. Require explicit selection for writes that previously
   required it. A query with no target intent keeps its in-memory mode.
3. Expand an embedded profile as a catalog target and a remote profile as a
   normalized server. Reject unsupported combinations, including remote access
   in builds without client support. For dataset commands use an explicit
   dataset first, then the existing ambient dataset in remote mode, then the
   instance dataset. Keep branch qualification and conflicting-branch errors.
   Never switch target after a lock, login or connection failure.

For example, a query with a dataset but no server can use the configured
default. A query reading local RDF input cannot. The UI launcher uses an explicit
selector, then the ambient server, startup selection, default selection and
finally the existing Desktop workspace. Direct GUI startup skips the ambient
server. A missing configured name stops startup with a
repair or selection prompt.

### Storage discovery

The CLI and Desktop resolve configuration before creating directories. Explicit
configuration paths win, followed by `SPARKLES_CONFIG`. Keep the existing
deployment fallback `SPARKLES_DEPLOYMENT` for serve and inspection.
A headless server without explicit configuration never scans a desktop
user's home.

For implicit client discovery, look for one of `sparkles.json`,
`sparkles.jsonc`, `sparkles.yaml` or `sparkles.yml` in the native application
config directory and the XDG config directory. Deduplicate identical files.
If distinct candidates exist, list them and require an explicit choice. Never
merge them by search order. On macOS this finds an XDG document on first
launch without a native bootstrap file. Read the chosen root once. Changing
its layout never restarts discovery or moves that root.

| Layout | Configuration and data roots |
|---|---|
| Native | Use the existing Tauri app config and data directories for `io.github.kclejeune.sparkles`. The CLI computes the same paths without linking Tauri. |
| XDG | Use `$XDG_CONFIG_HOME/sparkles` and `$XDG_DATA_HOME/sparkles`. Unset or empty values yield `~/.config/sparkles` and `~/.local/share/sparkles`, including on macOS. |

Reject relative XDG overrides. Without a declaration use native paths, except
that a root found only under XDG implies XDG. With no root, create one only
on an explicit edit. Keep native `recent.json` under config and `workspace`
under data for the unnamed Desktop workspace. Apply the root layout to these
defaults. A named managed catalog lives at `workspaces/NAME` below its data
root. Each instance's local UI state lives under `instances/NAME` below its
config root. An explicit directory always wins. Remote state holds preferences
only. Layout never relocates login records or a managed server.

Show resolved paths before switching layouts. If a previous managed location
contains data, require an explicit choice to reopen that path or initialize
a different one. Never silently copy, merge, erase or replace a populated
workspace with an empty one.

## Workbench and process boundaries

### Server and Kubernetes deployments

A standalone server or Helm deployment can mount the following document as
`sparkles.json`. The serving deployment is always the initial `self` entry.
It needs no configured URL. The optional web object names that entry,
supplies its environment and explicitly opts peers into publication.

```json
{
  "version": 1,
  "instances": {
    "qa": {
      "kind": "remote",
      "url": "https://qa.example.org/graphs",
      "environment": "staging"
    }
  },
  "web": { "name": "east", "environment": "prod", "publish": ["qa"] }
}
```

Require a valid display name, a badge from the same enumeration and a unique
ordered list of declared remote names. Reject collisions with the display
name, local paths, loopback peers, same-hostname peers regardless of port and
insecure publication. With no web object,
show only the current origin and omit an unknown badge. Never infer production
or local status from a hostname.

The public API contract adds `GET /api/v1/server/instances` to OpenAPI and
the server router. Use the same caller policy as server information and return
`Cache-Control: no-store`. Return `current` and an ordered `peers` array.

Each entry carries `id`, `name`, `environment` and `uiBase`. Peer ids and
display names both use the instance key. Use a relative base for the current
deployment. Publish no other config, paths on disk, account information,
credential references or session hints.
Operators must treat peer names and URLs as visible to every admitted UI user.
Pin the list to the request's config generation. A bad ConfigMap reload keeps
the previous list. A missing or forbidden endpoint leaves the current UI usable.

Multi-backend web and Kubernetes peers require distinct normalized hostnames
such as separate hostnames or subdomains. Distinct ports on one hostname do not
isolate browser sessions because browsers share cookies across ports on the
same host under RFC 6265 section 8.5, and Sparkles uses the same host-wide
cookie names and `Path=/`. The workbench resolves its deployment prefix at
startup. Over HTTPS the session
cookie carries the `__Host-` prefix, which browsers restrict to `Path=/`, so
peers sharing a hostname through either different ports or different path
prefixes would share session cookies and CSRF state and, when also sharing a
scheme and port, browser storage keys.

Validation of `web.publish` rejects duplicate normalized hostnames among
published peers regardless of port, and rejects any peer whose normalized
hostname matches `server.public_url` when configured. When that setting is
absent, `GET /api/v1/server/instances` omits any peer whose normalized hostname
matches the resolved request host, regardless of port, and records a
configuration diagnostic.

A path-prefixed deployment such as `https://qa.example.org/graphs` is supported
only when it uses a distinct normalized hostname and serves its assets, API
requests, redirects and navigation links under that base path rather than from
the host root. Supporting multiple independent browser deployments on one
hostname, whether separated by path prefix or by port, requires a separate
future change. That change must replace host-prefixed cookies with
deployment-scoped names covering session, CSRF and OIDC cookies, and for
path-prefixed deployments it must scope browser storage keys and cookie
paths by deployment prefix.

Both shells use the same keyboard-accessible top bar switcher and text badges.
Show the destination origin and path before leaving, repeat the badge on write
confirmations and distinguish production without relying on color. Honor dirty
edit guards. A browser selection navigates to the chosen deployment's own
`/ui/` under its base path. Drop the old query string, fragment and referrer.
Each destination serves its own list and authoritative badge. Configure reciprocal
lists for switching back, or use browser history. This keeps requests same-origin
and requires neither a server proxy nor cross-origin credential forwarding.
Each server authenticates the browser independently. A browser never reads the
machine's Desktop catalog.

Desktop instead opens a fresh trusted shell bound to the selected target.
Cancel old streams, polls and pending imports before replacing a view. Discard
late replies by view generation. Scope preferences, drafts and cache keys by
target, principal, dataset and branch where applicable. Refresh identity,
permissions, datasets and revision before enabling writes. Never replay a pending
write against a new target. Other windows retain their selections.

### Private Desktop bridge

Reserve `/_desktop/v1/` on the ephemeral Desktop listener. The
[HTTP contract](../../API.md) assigns Fuseki compatibility to `/$/` and
documented Sparkles operations to `/api/v1/`. A native save dialog or workspace
wipe has no server implementation. Including it under either prefix would
mislead clients about its availability. Keep the private routes out of OpenAPI,
generated clients, regular servers and the browser launcher. Move both callers
and handlers together without forwarding aliases for the old save and view paths.

| Method and suffix | Effect |
|---|---|
| `POST save` | The native dialog confirms a destination for streamed bytes. The supplied filename is a suggestion only. |
| `POST view` | A window reports dataset and theme for its own session. |
| `GET instances` | The shell reads sanitized choices, active selection and available actions. |
| `POST connect` | A selection by id opens a new view after the edit guard succeeds. |
| `POST exposure` | Native consent enables or revokes CLI access to the active embedded catalog. |
| `POST reset/preview` | A local action creates a short-lived plan and opens the native confirmation flow. |
| `POST reset/commit` | The shell submits the plan id. Execution also requires the native confirmation bound to that plan. |

Keep the public immutable assets under `/ui/`. Bind to ephemeral IPv4 loopback,
check the exact Host and reject foreign origins. Require the in-memory bearer
on every protected request, check the WebSocket offer and strip both before
dispatch. Bind private operations to a window-specific capability and current
view generation. A label in a body proves nothing. Require same-origin writes,
deny cross-origin preflights and reject unknown private paths before fallback.
Return 401 for missing credentials, 403 for a wrong origin or capability and
409 for stale state. Never log authorization material or a submitted plan.

For a remote selection Desktop serves only bundled code in the privileged
window. A native transport on that window's loopback origin relays supported
API, Graph Store and streaming requests to one fixed deployment base. Allow
only recognized methods and paths. Reject absolute URLs, traversal, encoded
separators, private prefixes, redirects and arbitrary upstream navigation.
Strip cookies, local authorization, forwarding headers and WebSocket secrets.
Attach the selected remote credential only on the outbound connection. Strip
response cookies and prevent upstream HTML or scripts from becoming shell
content. Preserve status, cancellation, streaming and access refusals. Open
external links outside the privileged window. Disable native imports and local
maintenance for remote views. A malicious peer cannot supply bridge commands.

### Launch and shared local access

The public launch command is `sparkles ui`. Prefer an installed Desktop
application and otherwise open the system browser. The mutually exclusive
desktop and browser flags force a mode. A forced unavailable mode fails with
an installation or connection diagnostic. Report the chosen target without
secrets. Pass a typed launch request through owner-only local IPC, including
when the single-instance application is already running. Start the GUI with
no target flags and wait for its acknowledgement. Keep OS document opening
separate. The `sparkles-desktop` executable gains no CLI parser.

A browser launch for a server opens its UI directly and uses normal web login.
For a local workspace, the CLI runs a foreground, loopback-only workbench
until interrupted, then drains it. Require a single-use pairing code shown in
the terminal and entered in the browser before granting a short-lived session.
Bind it to that listener, check Host and Origin, protect writes against CSRF
and expose no native controls. Never put credentials in a launch URL or argv.

A store path denotes one database. Mount it as `main` in an isolated temporary
catalog in either launch mode. Never initialize a server catalog inside the
store or claim ownership of its parent. Refuse a missing or busy store.
Cleanup removes only temporary catalog state. The normal store lock still
applies.

Desktop shares one embedded server among windows for a canonical directory.
CLI access starts off. After explicit consent, publish an atomic, owner-only
`desktop-session.json` in the resolved global config directory. Create the
directory with mode `0700` and the file with mode `0600`, or equivalent user-only
Windows ACLs. Serialize updates across processes. The overlay holds only discovery metadata.

```json
{
  "version": 1,
  "sessions": {
    "desk": {
      "origin": "http://127.0.0.1:49152",
      "generation": "a81c",
      "expiresAt": 1924992000,
      "channel": "desktop-a81c"
    }
  }
}
```

Decode the overlay with the unified version 1 reader in a restricted mode.
Derive the session type in the same schema definitions. Only the runtime
overlay accepts the sessions map. Reject it in static roots and includes.
The overlay rejects includes and every deployment field. Join sessions by
embedded name after static resolution for explicit selection or lock discovery. Require
version 1, closed fields, a future Unix expiry, literal loopback, private file
ownership and a live same-user IPC handshake. Treat the channel as an opaque
identifier under a fixed private IPC directory or named-pipe namespace.
Verify process identity, generation, canonical catalog identity and listener
ownership before issuing a short-lived data-only capability over IPC. Bind
it to the authenticated channel or a pinned listener so port reuse cannot
capture a bearer. Never export the WebView bearer. Reject exposure of remote
targets, arbitrary stores and administrative or bridge operations.

For example, the following command requests the live session for `desk`.
Use `@desktop/desktop` for the unnamed workspace.

```sh
sparkles query --server @desktop/desk --dataset main 'ASK {}'
```

A `@desktop/NAME` request authenticates solely with the short-lived capability
token issued over its authenticated IPC channel for that session and
generation. It ignores `SPARKLES_TOKEN`, any other ambient credential
environment variables and all saved CLI logins, including a saved login keyed
by the same loopback origin and port. If the IPC capability handshake fails,
refuse the request without falling back to environment variables, saved
credentials or an unauthenticated request.

The overlay cannot replace a static entry, default, path or credential. Refuse
malformed or unknown versions and ignore stale entries during normal use.
An explicit expired request fails without opening a store. Revoke access and
remove only the matching generation on opt-out, last close, reset and exit.
Expire crash remnants on the next validated read.

On a catalog lock conflict, offer **Connect to running local server** only
after verifying the owner. A cooperating local serve process advertises its
loopback base, process identity and canonical directory identity over the
same private IPC mechanism while holding the catalog lock. Key discovery
by directory identity, independent of user config search paths. It issues no
Desktop capability. Use its normal authentication. Match a Desktop owner only
through an opted-in session. A PID from `catalog.lock` alone is insufficient.
With no verified match, report the busy directory. Never probe arbitrary ports,
break a lock or retry as a writer. Noninteractive commands fail with an explicit
connection hint. Selecting a running server always yields a remote view.

### Login storage

Use one credential provider for the Rust client, CLI and native Desktop
transport. Desktop reuses the existing browser or device login flow through
native code. Only the selected account and login status reach the WebView.
Keep the normalized deployment base including its path as the
login key under a Sparkles service identifier. Two names for the same base
share a login. A changed URL never inherits the previous token. Preserve
explicit login, token verification, expiry, principal, token id and saved
default semantics. For ordinary remote CLI requests a nonempty `SPARKLES_TOKEN`
still wins. Saved-login operations and `@desktop/NAME` session requests ignore
`SPARKLES_TOKEN` and other ambient credential environment variables. A
`@desktop/NAME` request also ignores saved CLI logins and sends only its
IPC-negotiated capability token. Never persist the environment override or
forward it from Desktop.

Write secrets first to macOS Keychain, Linux Secret Service or Windows
Credential Manager. On an unavailable provider, including a headless host
without a service, automatically use a private fallback and report the
storage class. A locked keychain, denied access or cancelled prompt fails
without downgrading. Never fall through from a missing or unreadable keychain
record to an older token.

Keep the existing client credential directory independent of workspace
layout. Add `logins.json` version 1 with nonsecret metadata and provider
per base. For fallback writes use a private version 1 `login-secrets.json`
file there.
Enforce the same directory, file and ACL rules as the session overlay on
creation and every read. Reject links and unsafe ownership. Lock edits, sync
private temporary files and atomically replace them. Refuse unfamiliar
versions before modifying either file. A fallback file contains plaintext
accessible to its owner. Keep tokens out of unified documents, effective
output, logs, URLs, UI storage and session metadata.

Read existing private `credentials.toml` entries through the legacy reader.
On migration or the next login, write and verify a fresh provider record
before committing its index entry. Only then remove the old secret. Retain
the previous working login on failure. Mark migrated or logged-out bases so
a crash cannot reactivate stale file entries. A later available keychain can
promote a fallback through the same sequence. Logout attempts server revocation,
clears the selected saved login and default, and reports incomplete revocation
or local cleanup. It never erases another base. Server-side sealed settings
and backup keys stay outside this provider.

## Local recovery

### Danger Zone

Show two red buttons with explicit destructive text in Desktop settings.
Enable them only for an active, writable embedded workspace owned by this
application. For the unnamed workspace use `desktop` as its confirmation name.
Check eligibility again in native code on every request. Browser, remote,
attached loopback and temporary store views have no such capability.
An environment badge, URL, config path or recent entry cannot establish ownership.

| Action | Changes | Preserves |
|---|---|---|
| Reset Config | Clear Desktop-owned preferences, window history and local startup choices for the active layout. Restart into the local workspace chooser with defaults. | Keep catalogs, logins, server policy, shared definitions, includes and other layouts. |
| Wipe Data | Remove the selected managed catalog's datasets, indexes, history and local catalog state. Reopen the same managed location with a fresh persistent `main`. | Keep configuration, other workspaces, source files, external stores, credentials and backup repositories. |

Reset removes a selection only from a Desktop-created, user-owned root and
only when it points at the active local instance. Use the same lossless edit
as the CLI. Never delete a unified root wholesale. Show retained managed
settings in the preview. If external configuration controls startup, bypass
it once for the chooser and show where the next launch will read it.
Reset is separate from dataset settings reset and token revocation.

Wipe requires a private version 1 ownership record created with an empty
managed workspace and bound to the directory's filesystem identity and
layout. Do not infer ownership for an existing path after an upgrade. Refuse
unmarked or explicitly registered directories, mounted datasets, overlapping
roots, unrecognized contents, links, reparse points, mount crossings and
shared files. Reject filesystem roots, home, config and data roots themselves.
Never follow catalog references outside the managed tree.

### Confirmation and restart

1. The first click opens a native preview. Show the action, name, canonical
   absolute paths to change, affected datasets and windows, exclusions and
   whether recovery requires a backup. Require an explicit continue action.
2. A second native dialog requires typing `RESET CONFIG NAME` or
   `WIPE DATA NAME` exactly and pressing the matching red button. Focus
   Cancel by default. Bind the single-use plan to the action, window, target,
   generation, file identities and previewed contents. Expire it after one
   minute or any selection change. Accept no caller-supplied deletion path.
3. Honor unsaved changes in every affected window. Freeze opens and imports,
   revoke session access, drain the listener and workers, flush and wait for
   catalog release outside the registry mutex. Take the offline catalog lock
   and the config edit lock as appropriate. Revalidate the plan under lock.
   For a wipe, also acquire and hold verified per-dataset `sparkles.lock`
   leases matching `lock_candidate` and `LockedDeleteDir` in
   `crates/sparkles/src/catalog/delete.rs` for every dataset directory and
   staged entry before recording the manifest or moving files. Check each
   directory's identity before creating `sparkles.lock`, take a non-blocking
   exclusive lock on that file, verify the locked handle still names that
   entry without following links, and recheck the identity under the lease. A
   missing identity is permitted only for a staged directory whose removal has
   already begun. Direct `--store` writers lock only `sparkles.lock` without
   taking `catalog.lock`, so a busy or unverified dataset lock refuses the
   wipe cleanly before any manifest write, move or deletion. A changed target,
   failed drain, timeout or competing owner stops the action before deletion
   and requires a fresh preview.
4. For a wipe, retain the root and its locked `catalog.lock` while keeping
   each dataset's `LockedDeleteDir` lease paired with its verified directory
   handle through quarantine, deletion and recovery. Move only the verified
   entries into a private same-filesystem quarantine using directory handles
   without following links. Verify each dataset lock and call
   `Store::pin_before_root_move` before moving or deleting its directory. On
   platforms that forbid renaming or removing a directory while a child handle
   is open, drop the dataset lock immediately before the rename and reacquire
   and verify it at the new name before committing or removing data. Remove
   `sparkles.lock` last after clearing the rest of the dataset directory.
   Record a synced version 1 recovery manifest before moving anything. Block
   all participating openers while it exists. Before the durable commit marker,
   roll back moves on failure while holding verified dataset locks. After it,
   finish cleanup from the manifest under verified dataset locks and never
   restore a partially deleted tree. Use the same recovery rule for multi-file
   reset edits. Reject unknown versions or mismatched identities and leave
   evidence for manual recovery.
5. Release locks after cleanup and reopen through normal startup with fresh
   capabilities. Report failures and remaining paths. Never claim a clean
   restart while cleanup is pending. Wiping local files makes no guarantee
   of physical erasure or deletion of copies in backups.

## Delivery and acceptance

All six phases land enabled on `main` for v0.1.0. Cargo features still select
authentication and native credentials for minimal and headless builds. Only
Desktop depends on Tauri. Before promoting v0.1.0-rc.4 to v0.1.0, verify CI
and complete the macOS and Windows native account and packaged GUI checks
tracked by [Item 1827](../../ROADMAP-DETAILS.md#graph-interaction-ui).
These checks gate the release cut.
Update the configuration reference, CLI and Desktop guides, feature matrix,
roadmap and Outcome as each phase ships.

Paths below are relative to each named crate's `src` directory unless a
repository path is given. The Desktop sources live in `desktop/src-tauri/src`.
Run the affected packages through Boxington and the changed-package fast
gate. Use the UI and Desktop checks below whenever their surfaces change.
The targeted server tests run from the integration harness.

```sh
mbx test -p sparkles-server --test integration cli_targets
mbx test -p sparkles-server --test integration cli_query_targets
mbx test -p sparkles-server --test integration cli_update_targets
mbx test -p sparkles-server --test integration cli_auth
scripts/ci.sh --fast --changed origin/main
```

### Phase 1. Unified names and CLI

Extend `sparkles-runtime` in `config/mod.rs` and `config/document.rs`. Add
`config/instances.rs` for shared types, resolution and origins. In
`sparkles-cli`, extend `cli/commands/serve/plan.rs`, `cli/commands/config.rs`
and `cli/commands/serve.rs`. Register the new `cli/commands/instance.rs` in
`cli/commands/mod.rs`, `cli/mod.rs` and `cli/routes.rs`. Normalize selectors in
`cli/surface.rs`, `cli/dispatch.rs` and `cli/target.rs` before handler
selection. Update `cli/discovery.rs` and CLI help fixtures. Add both layout
choices for CLI paths in the runtime module `config/layout.rs`.
Phase 2 adds macOS bootstrap discovery and Desktop parity. Reserve the web
object until Phase 3.

Extend `crates/sparkles-server/tests/integration/` in `cli_config.rs`,
`cli_targets.rs`, `cli_query_targets.rs` and `cli_update_targets.rs`.
Round-trip both syntaxes, verify schema and effective origins, reject duplicate
names, cycles, invalid references and secret-bearing URLs. Exercise edits under
contention and read-only includes. Check profile collisions, aliases, branches,
local inputs, old bare server names, no-auth builds and a failed selection
that must send no request. Existing source connections must still load.

### Phase 2. Layout and bridge separation

Extend Phase 1's `config/layout.rs` in `sparkles-runtime` for shared discovery
in the CLI and Desktop. Move the handlers and clients together in
`main.rs`, `server.rs`, `download.rs` and `initialize.js`. Update
`workspace.rs` and `menu.rs` for per-window paths and existing recent history.

Check native upgrades, a first macOS launch with only XDG config, environment
overrides, both roots present, a per-instance override, relative paths and
populated old locations. Assert that discovery creates nothing. Test the new
save and view routes. Verify refusal of `/$/desktop/save` and `/$/desktop/view`,
foreign hosts, wrong windows, stale credentials and untrusted navigation.
Preserve download cancellation and WebSocket login.
Run the [Desktop checks](../../../desktop/README.md#development), including
`desktop/tests/initialize.test.mjs`, and verify server OpenAPI is unchanged.

### Phase 3. Browser switcher

Build on Phase 1. Add web validation to the shared types and publish the list
through `sparkles-runtime` in `state.rs`, `reload.rs`, `config_watch.rs` and
`http/operations.json`. Register the handler in `sparkles-http/src/lib.rs`
and document it in `sparkles-openapi` under `paths/admin.rs` and
`schemas/server.rs`. Regenerate `docs/openapi.json` and affected clients.
In `ui/src`, update `routes/+layout.svelte`, `lib/components/TopBar.svelte`,
`lib/app.svelte.ts`, `lib/auth.svelte.ts` and `lib/api.ts`. Add the shared
`lib/components/InstanceSwitcher.svelte`.

Test the same config directly and through
`deploy/helm/sparkles/templates/configmap.yaml` with `deploy/test-parity.py`.
Extend `cli_watch_config.rs` and `crates/sparkles-openapi/tests/integration/spec_parity.rs`.
Run `mise run ui:test` and `mise run ui:e2e` against two distinct normalized
hostnames with identical dataset names, including at least one deployment
mounted behind a non-root path prefix such as `/graphs`.

Verify rejection of same-hostname path-prefixed peers and peers differing only
by port on the same hostname in `web.publish`, including both duplicate peer
entries and collisions with `server.public_url`. Verify that when
`server.public_url` is unset, `GET /api/v1/server/instances` omits both
same-origin path-prefixed peers and peers differing only by port on the
resolved request host. Verify peer filtering, reload rollback, prefix
retention, prefixed static assets, API requests, client navigation, login
return paths, dirty edits, keyboard selection, badge visibility and
independent login and logout session cookie isolation. Assert that signing in
or out on one hostname never grants or clears a session on the other and sends
no request or credential to the previous origin.

### Phase 4. Credentials and launch

Build on Phases 2 and 3. Extend `sparkles-client` in `credentials.rs` and
`client.rs`, and `sparkles-runtime` in `remote/credentials.rs`, `remote/mod.rs`,
`remote/login.rs`, `remote/client.rs` and `auth/cli.rs`. Add platform adapters
behind client features. Update the client and Desktop manifests and both
lockfiles. Keep Tauri out of headless builds. Add `cli/commands/ui.rs` to
`sparkles-cli` through the Phase 1 command registry. In Desktop add
`launch.rs` and `transport.rs` and wire them into the Phase 2 shell and
switcher.

Extend `cli_auth.rs` and client credential tests with fake providers and
isolated native accounts on macOS, Linux and Windows. Cover unavailable,
locked and denied providers, insecure files, interrupted migration, path
isolation, logout and redaction. On each platform, run
`mbx test -p sparkles-client --features native-credentials --lib isolated_native_account -- --ignored`
in an isolated account with an unlocked keychain. The ordinary suite skips
this test because a headless session may lack a keychain or a D-Bus session.
Exercise both launch modes, existing-process handoff, failed pairing, store
lock contention and shutdown. Check that `sparkles ui --data-dir DIR` opens
the selected catalog and that `sparkles ui` rejects `--catalog` as an alias.
A hostile remote fixture must fail to invoke the bridge, set shell cookies
or receive local credentials through redirects, streams or WebSockets.

### Phase 5. Running local owners

Build on Phase 4. Add `config/session.rs` in `sparkles-runtime`, connect
`cli/commands/serve.rs` and `cli/target.rs` in `sparkles-cli`, and extend
Desktop's `workspace.rs`, `server.rs`, `launch.rs` and `menu.rs`. Use the
existing lock error in `crates/sparkles/src/catalog/mod.rs`.

Run competing processes against one catalog. Check opt-in, revocation,
simultaneous windows, stale overlays, PID and port reuse, a forged owner,
crash recovery and a real serving process with its own login. Run a
`@desktop/NAME` request while both a nonempty `SPARKLES_TOKEN` and a saved CLI
login for the same loopback origin are present, and assert that only the
IPC-negotiated capability token is sent. Verify that a failed IPC capability
handshake refuses the request without falling back to ambient environment
variables or saved credentials. Verify one writer throughout. A CLI session
cannot save files, reset, wipe or change server policy.

### Phase 6. Local recovery

Build on Phase 5. Add Desktop's `reset.rs` and the workbench component
`ui/src/lib/components/DangerZone.svelte`. Connect them through `main.rs`,
`workspace.rs`, `closing.rs` and `server.rs`. Implement the recovery check
at catalog open in `crates/sparkles/src/catalog/mod.rs`, reusing the verified
dataset-lock helpers in `crates/sparkles/src/catalog/delete.rs` and the
filesystem guards in `crates/sparkles/src/catalog/delete_fs.rs`.

Use disposable roots with sentinel files in adjacent workspaces, backups and
external mounts. Test both cancellation steps, invalid text, plan replay,
a swapped link, a second catalog owner, a competing direct `--store` opener
holding `sparkles.lock` on a dataset inside the managed catalog, a busy staged
entry during recovery, a stalled drain and a crash at every move and commit
boundary. Assert that the competing direct `--store` opener causes wipe to
refuse before creating a recovery manifest, moving entries or deleting data,
and that recovery refuses a busy staged entry without removing its contents.
Assert that reset retains all triples and wipe retains configuration and
leaves one empty main dataset. Direct requests from remote, browser and CLI
sessions must fail before any filesystem mutation.

## Provenance

The maintainer requested shared instance selection, private Desktop controls,
keychain storage, macOS XDG discovery and local recovery. The design follows
the repository's [configuration contract](../../reference/configuration.md),
[CLI](../../USAGE.md), [HTTP API](../../API.md), [Desktop implementation](../../../desktop/README.md)
and [U13](../U13-desktop-application/SPEC.md). It adopts no third-party
implementation. Platform adapter selection and license review belong to Phase 4.

## Outcome

Phase 1 adds named embedded and remote instances to version 1 documents,
offline CLI edits, per-entry provenance, CLI selection and native and XDG
paths. The startup selection is stored for later launch support. Phase 1 reserved the web object.

Phase 2 shares native and XDG discovery across Desktop and the CLI. Desktop
retains the unnamed workspace and recent history in each layout. It asks which
paths to use when the other layout holds data. The CLI requires an explicit
catalog path in that case. Save and view use the private Desktop listener with
a separate capability for each window. The old paths have no aliases.

Phase 3 publishes selected HTTPS workbenches through the server API and Helm
configuration. The request generation fixes the list. Hostname checks cover
path and port variants, including the request host without a public URL.
The browser resolves the deployment prefix on startup and navigates to each
peer's own UI and login. [Item 1827](../../ROADMAP-DETAILS.md#graph-interaction-ui)
tracks Desktop platform acceptance.

Phase 4 adds the versioned login index, verified provider replacement, legacy
migration and logout markers. The launcher sends an expiring typed request
through owner-only files and checks a per-request acknowledgement. A local
browser pairs with a foreground listener. Desktop opens new windows through
the private switcher and relays remote data through a fixed deployment base.
A private version 1 `login-journal.json` records the provider and generation
on each side of a replacement. Reopening storage under the lock retries
deletion of unpublished or superseded records until the provider confirms
their absence. A remote window refuses further requests after a login change.
Opening a new window refreshes identity, permissions and dataset revisions.

Phase 5 adds verified local owner discovery on catalog lock refusal. A local
server advertises its own address and keeps its login policy. Desktop publishes
a private version 1 session overlay after native consent. A separate loopback
listener verifies each stream through a private challenge file before receiving
HTTP. It admits only data operations with a two-minute capability. Sharing lasts
up to 24 hours and ends on revocation, last close or shutdown. The CLI joins
the session to the configured catalog identity and ignores both saved and
environment credentials. Item 1827 retains packaged platform verification.

Phase 6 adds local recovery to Desktop and the workbench settings.
A private version 1 ownership record identifies new managed workspaces.
The private bridge binds each one-minute plan to a window, selection and
inventory. Reset stages Desktop settings and uses the CLI source editor for
an owned startup selection. Wipe takes the offline catalog lock and verified
store leases before publishing its version 1 journal. Recovery restores
prepared moves and completes committed removal before the workspace reopens.
Item 1827 retains packaged recovery checks on macOS and Windows.

The v0.1.0 plan enables Phases 1 through 6 on `main` as they land. Item 1827
keeps native account and packaged GUI acceptance open for macOS and Windows.
The v0.1.0 release cut requires those runs and passing v0.1.0-rc.4 CI.

The client feature `native-credentials` selects `secret-service` 5.2 on Linux
for typed provider errors and explicit collection lock checks. It uses
`zbus` 5 for D-Bus error identification. On macOS and Windows `keyring` 3.6
selects the Apple and Windows native backends. The macOS adapter checks
`security-framework` status codes for service absence. These crates offer
MIT licensing, compatible with Apache-2.0 distribution. The server and
Desktop license inventories include the linked dependencies. Desktop alone
adds the WebSocket transport and Tauri shell.
