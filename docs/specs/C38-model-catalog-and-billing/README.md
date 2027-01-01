# C38. Model catalog and billing reconciliation

The [design](SPEC.md) is specified for `v0.1.1` and later. The offline catalog and the
settings picker of Phase 1 have shipped, and the [delivery record](OUTCOME.md) lists the
rest. [Item 536](../../ROADMAP-DETAILS.md#features) tracks bundled catalog metadata,
explicit `models.dev` synchronization, provider discovery, tiered per-attempt
cost estimation and billing reconciliation.

| Phase | Target | Scope | Status |
|---|---|---|---|
| 1 | `v0.1.1` | Normalized bundled snapshot, offline catalog adapter, exact endpoint and model ID mapping, `ModelsSettings.svelte` picker augmentation and fill action, CLI inspection, catalog provenance, opt-in flat-price fallback declining tiered and incomplete cache rates, and missing-price reporting | implemented in part |
| 2 | `v0.1.1+` | Explicit CLI, HTTP and UI sync or file import against `models.dev` with `ETag` conditional GET, versioned persistent cache with atomic writes and corruption recovery, provider-native discovery and deprecation warnings | specified |
| 3 | Later | Per-attempt tiered context pricing across retries, abandoned completions and ingest chunks, reasoning-token and TTL rate completeness checks, `models.dev` v2 shard support and exact billing reconciliation | specified |

Read the [design specification](SPEC.md), its
[offline catalog and sync contract](SPEC.md#2-offline-first-snapshot-and-explicit-sync),
its [mapping and precedence rules](SPEC.md#3-precedence-security-and-exact-mapping),
its [pricing and UI contracts](SPEC.md#4-pricing-completeness-tiered-accounting-and-ui)
and its [acceptance criteria](SPEC.md#6-acceptance-criteria). Its
[Provenance](SPEC.md#provenance) records the design sources. Existing provider
configuration, settings locks and Ask cost accounting are described in
[C18](../C18-natural-language-questions-and-ingest/SPEC.md#34-providers-keys-privacy-and-cost),
[C19](../C19-layered-settings.md#11-server-wide-model-settings),
[C28](../C28-chatgpt-model-access.md) and the
[configuration reference](../../reference/configuration.md#unified-configuration-and-file-schemas).
