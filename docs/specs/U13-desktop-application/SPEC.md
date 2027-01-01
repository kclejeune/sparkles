# Standalone desktop application

## Purpose

Provide an installable desktop version of the Sparkles UI that opens local datasets
and connects to remote Sparkles servers. Preserve the web interface's workflows,
permissions, query semantics and editing safeguards as both interfaces evolve.

## Architecture decision

Tauri v2 remains the shipped desktop shell and reuses the existing Svelte UI.
Keeping the evolving interface shared with the browser application ensures that
features and interactions advance together across both surfaces. Ongoing Tauri v2
work covers code signing, notarization, shared web and desktop parity checks and
WebView performance tuning.

Phase 3 keeps a native Rust desktop UI migration on the roadmap after the UI and
its interactions have stabilized. GPUI and Rune are the two candidate native UI
frameworks to evaluate before selecting one. Before starting full migration, build
a matched-dataset prototype for both GPUI and Rune, record the stable workflows
and document how future web changes will reach both applications. Cover the query
editor, graph rendering, ontology trees,
[U15 live dashboards](../U15-live-dashboards/README.md), accessibility and
keyboard navigation in the evaluation and migration plan.

Record startup time, primary interaction latency, idle and workload memory
footprint, frame times, large tree and graph interaction, cross-platform behavior
and widget, editor and diagram parity for the shipped Tauri v2 baseline and both
the GPUI and Rune prototypes. Use matched datasets and hardware and report the
supported operating systems. Set measurable acceptance thresholds from the shipped
Tauri v2 application before timing the native candidates. Select one framework and
cut over only after the chosen candidate meets the agreed performance and parity
requirements.

## Application contract

The application offers local datasets without requiring a separately managed server,
and authenticated connections to remote servers. The architecture decision specifies
whether local operation embeds the engine or manages a bundled server, and defines
its lifecycle, exclusive store ownership, crash recovery and upgrade compatibility.
Reuse the existing engine and API contracts rather than introducing desktop-specific
query or ontology semantics.

Keep dataset, branch and revision scope explicit. Preserve access checks, commit
preconditions, write previews, cancellation and unsaved-edit warnings. Store credentials
through an operating-system credential facility and keep them out of URLs and logs.
Define trusted application content, remote navigation, file access and any native
bridge so a remote server or dataset cannot gain local privileges.

## Delivery and acceptance

Phase 1 selects Tauri or Electron and produces a representative prototype covering
query editing and results, a large ontology tree, an entity edit with a stale-commit
conflict, and Explore's graph interaction. Document what can be shared with the web UI,
what must be implemented separately and how a web change reaches the desktop release.

Phase 2 delivers the Tauri v2 desktop shell and installers for the supported
operating systems. Cover local dataset creation and reopening, clean shutdown,
recovery after a forced exit, authenticated remote connections, code signing,
notarization, shared web and desktop parity checks and WebView performance tuning.
Document packaging, updates and the compatibility policy before shipping.

Phase 3 evaluates GPUI and Rune through a matched-dataset prototype comparing
primary interaction latency, memory footprint, cross-platform behavior and widget,
editor and diagram parity including
[U15 live dashboards](../U15-live-dashboards/README.md), then migrates the
stabilized interface to the selected native Rust framework. Use the shipped
Tauri v2 desktop application as the workflow and measurement baseline, keep it
available during evaluation and migration and switch releases only after the
chosen candidate passes parity and performance acceptance. Record remaining web
maintenance responsibilities before retiring the Tauri v2 desktop shell.

Use shared fixtures and workflow expectations for the desktop and web interfaces.
Verify the main pages, rendering preferences, keyboard actions, accessibility, graph
scope, read-only access and editing conflicts. Record any deferred surface explicitly
in the capability documentation and roadmap. Benchmark the release build against the
agreed baseline under thresholds set before each comparison before claiming a
performance gain.

## Dependencies

Build on the shared application shell and rendering policy, then the initial
workbench hierarchy, metrics and inferred views in the roadmap's UI sequence.
The Phase 3 native UI evaluation also tracks post-`v0.1.0` workbench surfaces
such as [U15 live dashboards](../U15-live-dashboards/README.md) so widget,
editor and diagram parity reflects the full interface. Evaluation can proceed
while later web features are developed, but delivery must include a plan for
keeping those features aligned. Correctness and performance regression repairs
retain priority over this application.

## Provenance

This design records the maintainer's request to start with Tauri or Electron sharing
the web UI, then migrate to GPUI once the UI and its interactions stabilize.
A subsequent revision added Rune as a second Phase 3 native Rust UI candidate
alongside GPUI. It draws its behavioral contract from the existing Sparkles UI and
engine. No external framework implementation or third-party source code was used to
choose an architecture. Framework support, licensing and platform constraints remain
evaluation work.

## Outcome

The Tauri v2 desktop shell has shipped with an in-process Sparkles runtime on
an ephemeral loopback port, alongside the Linux Nix package `sparkles-desktop` and
platform bundles for macOS app archive and DMG, Linux AppImage and Debian package,
and Windows MSI and NSIS installers. Authenticated remote-server connections and
shared keychain logins under [U14](../U14-unified-connections/README.md) have
shipped on `main`, while packaged macOS and Windows platform verification remains
open under item 1827. The [desktop guide](../../../desktop/README.md) documents
local packaging, remote instances and runtime behavior.

Tauri v2 remains the shipped desktop shell. Code signing, notarization, shared
web and desktop parity checks, WebView performance tuning and the Phase 3 GPUI
and Rune native Rust UI evaluation and migration remain open under
[item 746](../../ROADMAP-DETAILS.md#graph-interaction-ui).

Desktop checks for updates only after the user enables it, and an air-gapped setting
suppresses all update traffic. Standalone installations verify the signed release manifest
and package, then install after confirmation. Homebrew and Debian installations show the
upgrade command, and Nix installations have no updater. The
[desktop guide](../../../desktop/README.md#updates) describes the controls.
