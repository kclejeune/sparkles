# U13: Standalone desktop application

> **Status:** implemented in part

[Roadmap item 746](../../ROADMAP-DETAILS.md#graph-interaction-ui)
orders the work after the shared shell and the initial workbench features.

The [design](SPEC.md) calls for a desktop application covering the existing web UI,
with local datasets and remote server connections. The initial application uses
Tauri or Electron to reuse the web UI while its design evolves. A later migration to
GPUI follows once the UI and its interactions stabilize, with measured performance
and parity checks before the cutover.

The Tauri v2 local-dataset shell has shipped with an in-process Sparkles runtime,
a Linux Nix package named `sparkles-desktop` and platform installers built for
macOS, Linux and Windows. Remote-server connections remain open under
[U14](../U14-unified-connections/README.md) and item 1827. Code signing,
notarization, shared parity checks and the optional GPUI migration remain open under
item 746. Auto-update checking and installation remain open under item 1829. The
[desktop guide](../../../desktop/README.md) covers local packaging and operation,
and the [workbench tour](../../features/ui-tour.md) describes the interface.
