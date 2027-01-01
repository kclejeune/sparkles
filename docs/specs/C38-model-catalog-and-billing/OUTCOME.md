# C38 delivery record

The [landing page](README.md) lists the phases, and the [design](SPEC.md) holds their
contracts. This record covers the part of Phase 1 that is implemented and names the part
that is not.

## Phase 1 delivery

### Bundled snapshot

`crates/sparkles-runtime/src/models/catalog.rs` reads
`crates/sparkles-runtime/src/models/catalog/bundled.json`, which is compiled into the
binary. No code path opens a connection for the catalog.

- The snapshot holds 132 models of Anthropic, Google, OpenAI and OpenRouter, normalized
  from `models.dev` under its MIT license, which is kept beside the file. The third-party
  notices of the server and the desktop application carry that license, so the release
  archives, the container images and the Nix packages ship it.
- A record holds the name, release date, status, context, input and output limits,
  capabilities and reference prices. Embedding models carry `mode: "embedding"` and no
  output limit, since the source states their vector size in that member.
- The reader checks `formatVersion` before the rest of the file and refuses a version or a
  member that it does not know. An endpoint, a header or the name of a key therefore
  cannot enter with a refresh.
- The selection keeps models that answer in text with tool calls and structured output,
  and embedding models. OpenRouter is limited to recent models of ten vendors, without
  its aliases and variants.

The snapshot was written by a one-time conversion. The normalizer that Phase 2 needs for
sync and import becomes the tool that refreshes it.

### API

The catalog is part of `GET /api/v1/server/models`, which already needs the server-admin
permission. The answer gained two members.

| Member | Content |
|---|---|
| `catalog` | The snapshot with its provenance, the official `endpoints`, and a `pricingStatus` for each model |
| `providers[].catalogProvider` | The catalog provider that the provider's kind and official endpoint match, absent for every other endpoint |

The separate route `GET /api/v1/server/models/catalog` of the design comes with the sync
and import routes of Phase 2. The OpenAPI schema `ModelProviders` allows additional
members and does not describe these two yet.

Matching follows [the mapping rules](SPEC.md#33-exact-provider-endpoint-and-model-id-mapping).
The `ollama` and `local` kinds match no catalog provider, and model IDs are compared
exactly.

### Locks and pins

The catalog changes no setting. A value chosen from it is written through the `models`
settings route and meets the same rules as a typed one. The server refuses a path in
`server.locked`, and every path under `--lock-config`, with status 409. It refuses a stale
`If-Match` with status 412.

`pinned` has no effect in the settings form, as the
[governance table](SPEC.md#31-precedence-and-governance) says. It decides how startup
flags and environment variables resolve, and is not a runtime lock.

### Settings picker

- A model field of a provider that matches the catalog is a searchable list. It shows the
  models the configuration names first and then the catalog's, with limits, capabilities
  and a badge for beta and deprecated models. Any other ID can be typed. Role lists offer
  only the models that `allowedModels` permits, configured ones included.
- A provider without a match, such as a gateway, keeps its previous suggestions.
- **Fill unset fields** sets `contextTokens` and `maxOutputTokens` where neither the model
  nor the provider's defaults set them and no lock covers them. It edits the form, so the
  values are reviewed and saved with the other changes.
- The suggestions, the catalog match and the values to fill follow the form with its unsaved
  changes, such as a new provider default, price, endpoint, cache lifetime or allowed model.
- An option that a lock names is read-only in its card, while the other options of the model
  stay editable. A model with a locked option cannot be removed.
- Reference prices are filled only when asked for, and only as a whole `pricing` block.
  They are not offered when they are tiered, lack a cache rate, or lack the 1-hour write
  rate for a provider that uses that lifetime.
- The section is read-only when the server's policy refuses changes of the model
  configuration, as `--lock-config` does, and also until that policy has been read.

## Remaining Phase 1 work

These parts of the Phase 1 scope are not implemented and stay under
[roadmap item 536](../../ROADMAP-DETAILS.md#features).

- The `catalogProvider` and `catalogModel` settings that map a gateway explicitly.
- The inspection of catalog entries from the CLI.
- The opt-in price fallback `catalogPricing`, with `costStatus`, partial totals and
  `pricingProvenance` in cost reports. Missing prices are still counted as zero.
- The OpenAPI description of the two new response members, with the generated clients.

## Acceptance

| Criterion | State | Evidence |
|---|---|---|
| A1 | Met for the catalog | The snapshot is compiled in and the module has no client. `the_model_catalog_is_advisory` lists it without a model configuration. |
| A2 | Met for the fill action | `model-catalog.test.ts` covers explicit, empty and zero prices. The runtime fallback does not exist. |
| A3 | Met for endpoint matching | `endpoints_match_exactly` and `model_ids_are_exact`. Explicit gateway mapping remains. |
| A4 | Met for the reader | `unknown_versions_and_members_are_refused`. Import is Phase 2. |
| A6 | Open | `pricingStatus` classifies the records. Cost reports are unchanged. |
| A8 | Partly covered | `models-settings.svelte.dom.test.ts` and `model-catalog.test.ts` cover the fill action, nested locks, `allowedModels`, the sent `If-Match` and the suggestions of an unmatched provider. No test covers a refused `If-Match` with the catalog, or that a deprecated model leaves roles and routing unchanged. |

A5, A7 and A9 belong to later phases.
