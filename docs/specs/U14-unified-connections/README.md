# U14. Named Sparkles instances

The [design](SPEC.md#outcome) covers named CLI targets and published web peers.
Desktop shares storage discovery and [saved logins](../../USAGE.md#saved-logins) with the CLI. The [launcher](../../USAGE.md#workbench-launch) opens a local or remote workbench.
[Item 1827](../../ROADMAP-DETAILS.md#graph-interaction-ui) covers instance
selection, credentials and local recovery. [U13](../U13-desktop-application/README.md)
owns application packaging and interface parity.

| Phase | Scope | Earliest release |
|---|---|---|
| 1 | The unified configuration and CLI name local workspaces and HTTP servers. | v0.1.0 |
| 2 | Desktop moves its private routes and shares storage discovery with the CLI. | v0.1.0 |
| 3 | A server publishes selected peers to the web workbench. | v0.1.1 or later |
| 4 | The CLI and Desktop share keychain logins and open instances through one launcher. | v0.1.1 or later |
| 5 | The CLI and Desktop recognize [running local owners](../../USAGE.md#running-local-owners). | v0.1.1 or later |
| 6 | Desktop can reset local preferences or wipe one managed workspace. | v0.1.1 or later |

The [configuration reference](../../reference/configuration.md#unified-configuration-and-file-schemas),
[CLI guide](../../USAGE.md) and [Desktop guide](../../../desktop/README.md)
describe the current interfaces.
