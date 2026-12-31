# U13: Standalone desktop application

> **Status:** implemented in part

[Roadmap item 746](../../ROADMAP-DETAILS.md#graph-interaction-ui)
orders the work after the shared shell and the initial workbench features.

The [design](SPEC.md) defines a desktop application covering the web UI, local
datasets and authenticated remote server connections. Tauri v2 remains the
shipped desktop shell so the desktop application shares the evolving Svelte
workbench while receiving code signing, notarization, shared web and desktop
parity checks and WebView performance tuning. Phase 3 keeps a native Rust
desktop UI migration on the roadmap once the interface and its interactions
stabilize. Before selecting a framework, Sparkles evaluates GPUI and Rune
through a matched-dataset prototype comparing primary interaction latency,
memory footprint, cross-platform behavior and widget, editor and diagram parity
including [U15 live dashboards](../U15-live-dashboards/README.md).

The Tauri v2 desktop shell has shipped with an in-process Sparkles runtime, a
Linux Nix package named `sparkles-desktop` and platform installers built for
macOS, Linux and Windows. Authenticated remote-server connections and shared
keychain logins under [U14](../U14-unified-connections/README.md) have shipped
on `main`, while packaged macOS and Windows platform verification remains open
under item 1827. Code signing, notarization, shared parity checks, WebView
performance tuning and the GPUI and Rune native Rust UI evaluation and
migration remain open under item 746. Auto-update checking and installation
remain open under item 1829. The [desktop guide](../../../desktop/README.md)
covers local packaging, remote instances and operation, and the
[workbench tour](../../features/ui-tour.md) describes the interface.
