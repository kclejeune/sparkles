# C38. Model catalog and billing reconciliation

[Status and phase summary](README.md)

## 1. Goals and scope

Model limits, capabilities and token prices are currently entered by hand in
each provider configuration (`crates/sparkles-runtime/src/models/config.rs`).
The hardcoded presets in `crates/sparkles-runtime/src/models/presets.rs` cover
only one starter model per provider, and `crates/sparkles-runtime/src/assistant.rs`
coerces missing per-step cost estimates to zero during rollup. Operators also
have no offline catalog picker in `ui/src/lib/components/ModelsSettings.svelte`
and must run `scripts/provider-spend` outside the server to compare estimated
spend against provider billing APIs.

This design integrates `models.dev` as an optional, versioned metadata and
reference pricing source while keeping Sparkles offline by default. It extends
model provider configuration in
[C18 §3.4](../C18-natural-language-questions-and-ingest/SPEC.md#34-providers-keys-privacy-and-cost),
layered server settings in
[C19 §11](../C19-layered-settings.md#11-server-wide-model-settings) and
per-attempt admission in
[C22](../C22-graph-rag-community-summaries.md). Personal ChatGPT-plan access in
[C28](../C28-chatgpt-model-access.md) remains a separate model-access path and
is never billed with API-key token rates.

Goals for this design cover five areas:

- Offline deployments and default configurations make zero outbound network
  calls to `models.dev` or any catalog host.
- Operator-configured pricing, limits, field locks, pinned root values and
  settings concurrency tokens stay authoritative.
- Automatic catalog matching binds only normalized official endpoints with exact
  case-sensitive model IDs, avoiding silent mispricing on proxies and local
  models.
- Cost reporting distinguishes missing, partial, unsupported and catalog-derived
  estimates, and evaluates tiered pricing per HTTP attempt.
- Administrators inspect catalog entries from the CLI and fill unset fields in
  `ModelsSettings.svelte` without losing free-text entry or allowlist checks.

Non-goals exclude automatic background phone-home polling, importing provider
endpoints or credentials from external registries, silent model migration on
deprecation and replacing operator billing ledgers with third-party estimates.

## 2. Offline-first snapshot and explicit sync

### 2.1 Bundled normalized snapshot

Sparkles ships a small, normalized snapshot compiled into the runtime inside
`crates/sparkles-runtime/src/models/`. The snapshot covers common hosted
providers (Anthropic, OpenAI, Google and OpenRouter) and strips all upstream
operational fields. Because it lives inside the binary, default and air-gapped
deployments resolve catalog suggestions, metadata inspection and opt-in
reference pricing with zero network requests.

The normalized internal catalog envelope carries an explicit integer
`formatVersion` (starting at 1), source provenance (`source`, `retrievedAt` and
`snapshotRevision`) and a map of catalog providers to exact model records:

```json
{
  "formatVersion": 1,
  "source": "models.dev-bundled",
  "snapshotRevision": "v0.1.1-2026-12-30",
  "retrievedAt": "2026-12-30T00:00:00Z",
  "providers": {}
}
```

Any reader that encounters an unknown `formatVersion` refuses the file cleanly
instead of guessing its layout.

### 2.2 Explicit sync, import and persistent cache

Refreshing catalog data from `models.dev` happens only on explicit operator
action through the CLI or an authenticated server-admin HTTP route. Sparkles
never phones home on server startup, on settings reload, when opening the web UI
or during model calls.

```sh
sparkles ai models catalog inspect anthropic/claude-sonnet-5-5
sparkles ai models catalog sync
sparkles ai models catalog import ./models-dev-api.json
```

Server administrators trigger the same operations through
`GET /api/v1/server/models/catalog`, `POST /api/v1/server/models/catalog/sync`
and `POST /api/v1/server/models/catalog/import`, subject to server-admin
authorization and `--lock-config` policy checks.

Explicit sync fetches `https://models.dev/api.json` in v1 and supports future
v2.0 per-provider shards through the same versioned adapter interface. Sync
obeys `OutboundPolicy` for timeouts, maximum response bytes and destination
checks.

Conditional requests send `If-None-Match` with the cached `ETag` and keep the
active cache unchanged on a 304 Not Modified response. Offline import accepts a
local v1 JSON file or v2 shard directory and validates it through the same
normalizer.

Synced and imported catalogs persist to a versioned cache file under the server
data directory (or the CLI cache directory for standalone commands). Writes
stage to a sibling temporary file, flush with `fsync` and atomically rename into
place. If a cached file is truncated, fails JSON or schema validation or carries
an unsupported `formatVersion`, Sparkles quarantines or ignores the corrupt
cache, records a structured diagnostic warning and falls back to the bundled
snapshot so startup and model calls continue unaffected.

## 3. Precedence, security and exact mapping

### 3.1 Precedence and governance

Operator configuration in `crates/sparkles-runtime/src/models/config.rs` and
layered settings in `crates/sparkles-runtime/src/settings/server.rs` remain the
source of truth.

| Configuration aspect | Authoritative source | Catalog behaviour |
|---|---|---|
| Explicit `pricing` block | Operator config (`--config`, `--model-config` or runtime `models.json`) | Never merged with catalog pricing; zero prices and explicit cache defaults win in full |
| Limits and capabilities | Explicit per-model or provider defaults in `ProviderConfig` | Catalog fills only unset fields when explicitly applied or opted in |
| Locks and pins | `server.locked`, root deployment `pinned` and `--lock-config` | Refuses runtime edits on locked or pinned paths with `409 locked-by-config` |
| Optimistic concurrency | Settings `ETag` and `If-Match` on `/api/v1/server/settings/models` | Catalog fill writes submit `If-Match` and reload on `412` |
| In-flight requests | Captured `Arc<Models>` snapshot and `Models::revision` | Active requests retain their pricing and limits until completion |

Any explicit `pricing` object on a model entry or provider default, including
`0.0` prices and cache-write or cache-read defaults derived from
`inputPerMTok`, replaces catalog pricing completely. Sparkles never blends
catalog cache rates into an operator-supplied `pricing` object.

Catalog-derived runtime pricing fallback is opt-in (controlled by an explicit
provider or server setting such as `catalogPricing`), so upgrading Sparkles
never changes cost accounting unexpectedly. Effective configuration inspection
in the CLI and `GET /api/v1/server/models` report field provenance,
distinguishing declared, runtime, default and catalog sources.

### 3.2 Security boundary

`models.dev` entries include upstream fields such as API endpoint URLs,
environment variable names, authentication hints and SDK identifiers. Sparkles
discards all operational fields during normalization.

- Never import endpoint URLs, API keys, secret names, HTTP headers, TLS options
  or request-body overrides from `models.dev`.
- Never write secrets or mutate `allowedModels`, provider endpoints or `roles`
  during catalog sync or import.
- Keep `models.dev` isolated to advisory limits, capabilities, deprecation
  status and optional reference pricing.

### 3.3 Exact provider, endpoint and model ID mapping

Automatic catalog matching runs only when both the provider kind and the
normalized endpoint URL match a trusted official upstream host.

| Provider kind | Normalized official endpoint | Catalog provider |
|---|---|---|
| `anthropic` | `https://api.anthropic.com` | `anthropic` |
| `openai` | `https://api.openai.com/v1` | `openai` |
| `openai` | `https://generativelanguage.googleapis.com/v1beta/openai` | `google` |
| `openai` | `https://openrouter.ai/api/v1` | `openrouter` |

Endpoint normalization lowercases the scheme and host, removes a redundant
`:443` port and trims a trailing slash. Automatic matching requires `https` and
rejects URLs containing userinfo, queries, fragments or extra path prefixes.

Model lookup uses exact case-sensitive string equality on the configured model
ID, preserving slashes, dots, version suffixes and aliases (such as
`anthropic/claude-sonnet-4-5` on OpenRouter or dated snapshots). Sparkles never
derives billing identity from display names, case folding, prefix stripping or
canonical lab model IDs.

Custom gateways, enterprise proxies, Bedrock, Vertex, Azure and loopback
endpoints never auto-match hosted catalog providers. Operators opt in explicitly
by setting `catalogProvider` on `ProviderConfig` and, when a gateway renames
model identifiers, `catalogModel` on `ModelOptions`.

Hosted catalog pricing never applies to `Kind::Ollama` or `Kind::Local`
embedding providers. Personal ChatGPT-plan connections
([C28](../C28-chatgpt-model-access.md)) are excluded from API-key catalog
pricing and never mix into API cost totals.

## 4. Pricing completeness, tiered accounting and UI

### 4.1 Missing prices, provenance and partial totals

A step without an applicable operator or opted-in catalog price reports
`costStatus: "unknown"` and omits `estimatedCost` instead of writing `0.0`.
Aggregated totals across multi-step asks, ingestion runs and daily usage in
`crates/sparkles-runtime/src/assistant.rs` track priced and unpriced counts
separately:

- When every step in a rollup has a complete price, `costStatus` is `complete`.
- When no step has a price, `costStatus` is `unknown` and `estimatedCost` is
  omitted.
- When priced and unpriced steps combine in one ask or daily rollup,
  `costStatus` is `partial`, and the response reports the unpriced step or token
  count alongside the partial dollar total.

Every catalog-derived model description and cost estimate carries a
`pricingProvenance` object whose `origin` field distinguishes operator and
catalog rates.

Catalog-derived provenance records `source`, `retrievedAt` and
`snapshotRevision` so every estimate identifies the snapshot that produced it.

### 4.2 Per-attempt tiered pricing and v1 limitations

`Models::call_prompt` in `crates/sparkles-runtime/src/models/mod.rs` currently
accumulates `Usage` across retries into `StepRecord` before calling
`Usage::cost`. That order misprices tiered context windows because two small
attempts can cross a threshold only when summed.

In Phase 3, tiered context pricing evaluates each HTTP attempt individually at
settlement inside `Models::call_prompt` and
`client::send_admitted_cancellable`, covering rate-limit retries, schema
corrections, structured-output fallbacks, abandoned late completions and
per-chunk document ingestion. Each attempt determines its tier from that
attempt's prompt token count (`input + cache_write_5m + cache_write_1h +
cache_read`) and adds the attempt's settled cost to `StepRecord`.

Reasoning token accounting avoids double-counting. When a provider already
includes reasoning or thinking tokens inside billed completion tokens (as OpenAI
`completion_tokens` and Anthropic `output_tokens` do), Sparkles prices output
once at the output rate and applies a separate reasoning rate only for providers
that report disjoint reasoning token counts.

When `models.dev` v1 metadata cannot express exact billing semantics, Sparkles
refuses to fabricate a rate:

- If a v1 entry collapses strict (`>`) versus inclusive (`>=`) tier boundaries
  near a request's prompt size, or relies on unsupported modality or regional
  tiers, the step marks `costStatus: "unsupported"` with a structured reason.
- If an attempt records 5-minute or 1-hour cache writes (`cache_write_5m` or
  `cache_write_1h`) and the catalog entry omits TTL-specific cache-write rates,
  the step marks `costStatus: "incomplete"` instead of substituting a guessed
  multiplier.

### 4.3 Separate limits, provider discovery and deprecation warnings

Catalog records keep `contextTokens`, `maxInputTokens` and `maxOutputTokens`
distinct rather than overwriting total context length with an input-only limit.
Phase 2 adds explicit provider-native discovery for endpoints that publish
authoritative model metadata, such as Anthropic `GET /v1/models` (input and
output limits, effort levels and structured-output capabilities). Provider-native
metadata takes precedence over `models.dev` for limits and capabilities while
still yielding to explicit operator configuration.

When a configured model is marked deprecated or retired in the catalog or
provider discovery response, Sparkles surfaces warnings in
`GET /api/v1/server/models`, CLI inspection and the web UI. Deprecation
warnings never alter configured `roles`, edit files or reroute live requests.

### 4.4 Web UI integration in `ModelsSettings.svelte`

`ui/src/lib/components/ModelsSettings.svelte` and
`ui/src/lib/models-settings.ts` extend the existing provider editor without
breaking layered settings semantics:

- Replace the static `modelSuggestions` list with a searchable catalog picker
  filtered to the provider's matched or explicitly mapped catalog provider,
  while always allowing arbitrary free-text model IDs and enforcing
  `allowedModels` validation.
- Display catalog provenance and freshness (bundled or synced source, retrieval
  date, snapshot revision and deprecation or retirement badges) in the Models
  panel.
- Provide a lock-aware **Fill unset fields** action per model entry that
  populates only currently unset, unlocked fields (`contextTokens`,
  `maxOutputTokens` and optional reference pricing).
- Disable fill actions for paths locked by `server.locked`, root `pinned` or
  `--lock-config`, and submit changes through the settings panel with
  `If-Match`.

## 5. Phased delivery plan

| Phase | Target | Scope |
|---|---|---|
| 1 | `v0.1.1` | Normalized bundled snapshot, offline adapter, exact endpoint and ID mapping, `catalogProvider`/`catalogModel` opt-in, `ModelsSettings.svelte` picker and lock-aware fill, CLI inspection, provenance, opt-in flat-price fallback and `unknown`/`partial` reporting |
| 2 | `v0.1.1+` | Explicit CLI, HTTP and UI sync or offline import of `models.dev` `api.json`, `ETag` conditional GET, versioned atomic cache with corruption recovery, Anthropic `/v1/models` discovery and deprecation warnings |
| 3 | Later | Per-attempt tiered context pricing across retries and ingest chunks, reasoning-token and TTL completeness checks, `models.dev` v2 shard support and admin-authorized billing reconciliation over `scripts/provider-spend` |

Phase 3 billing reconciliation compares Sparkles' daily per-provider and
per-model usage and estimated cost records against organization usage and cost
APIs (such as OpenAI `/v1/organization/usage/completions` and
`/v1/organization/costs`, and Anthropic
`/v1/organizations/usage_report/messages` and
`/v1/organizations/cost_report`) using an explicitly configured administrator
secret, preserving the read-only and no-key-logging guarantees of
`scripts/provider-spend`.

## 6. Acceptance criteria

1. **A1 (Offline guarantee):** Starting `sparkles serve`, opening
   `ModelsSettings.svelte`, listing `/api/v1/server/models` and running Ask
   with no network access performs zero outbound connections to `models.dev`
   and resolves bundled catalog entries cleanly.
2. **A2 (Explicit pricing precedence):** A provider entry with an explicit
   `pricing` block, including `0.0` rates or omitted optional cache rates,
   produces identical estimates with catalog fallback enabled or disabled and
   never mixes catalog fields into that block.
3. **A3 (Exact mapping and isolation):** Official endpoints match only exact
   case-sensitive model IDs, OpenRouter slash IDs never fall back to direct lab
   pricing and custom gateways require explicit `catalogProvider`. Local
   Ollama (`Kind::Ollama`), local embedding (`Kind::Local`) and C28
   personal-plan providers never inherit hosted catalog pricing.
4. **A4 (Security stripping):** Importing a `models.dev` payload containing
   custom `api` URLs, `env` keys or headers leaves provider endpoints, secrets,
   headers, `allowedModels` and `roles` untouched.
5. **A5 (Sync and cache resilience):** Explicit sync sends `If-None-Match`,
   handles `304 Not Modified`, writes atomically and falls back cleanly to the
   bundled snapshot with a diagnostic warning when the cache file is corrupted
   or uses an unknown `formatVersion`.
6. **A6 (Missing and partial cost status):** Unpriced steps omit
   `estimatedCost` with an unknown `costStatus`, mixed rollups report a partial
   status with unpriced counts, and catalog-derived estimates carry source,
   retrieval date and snapshot revision in `pricingProvenance`.
7. **A7 (Per-attempt tiers and reasoning tokens):** Two retries below a context
   tier threshold whose combined prompt tokens exceed the threshold are both
   priced at the lower tier; OpenAI and Anthropic reasoning tokens included in
   output are not billed twice; ambiguous v1 boundaries or missing cache-write
   TTL rates report `unsupported` or `incomplete`.
8. **A8 (UI lock awareness and deprecation safety):** In
   `ModelsSettings.svelte`, **Fill unset fields** skips populated and locked
   fields, honors `If-Match` conflicts and `allowedModels`, and deprecated model
   warnings do not alter roles or routing.

## Provenance

The design draws on the Sparkles model configuration, settings, admission,
assistant accounting and billing prototype in
`crates/sparkles-runtime/src/models/mod.rs`,
`crates/sparkles-runtime/src/models/config.rs`,
`crates/sparkles-runtime/src/models/client.rs`,
`crates/sparkles-runtime/src/models/admission.rs`,
`crates/sparkles-runtime/src/settings/server.rs`,
`crates/sparkles-runtime/src/assistant.rs`,
`ui/src/lib/components/ModelsSettings.svelte`,
`ui/src/lib/models-settings.ts` and `scripts/provider-spend`, together with
[C18](../C18-natural-language-questions-and-ingest/SPEC.md#34-providers-keys-privacy-and-cost),
[C19](../C19-layered-settings.md#11-server-wide-model-settings),
[C22](../C22-graph-rag-community-summaries.md) and
[C28](../C28-chatgpt-model-access.md).

External references consulted during design are the public MIT-licensed
`models.dev` catalog schema (`api.json` v1 and planned `v2.0` per-provider
shards), Anthropic's `/v1/models` and organization usage and cost API
documentation, and OpenAI's organization usage and cost API documentation. No
third-party runtime code is vendored.

## Outcome

This specification is designed and unimplemented. Delivery is tracked under
[roadmap item 536](../../ROADMAP-DETAILS.md#features) starting in `v0.1.1`.
