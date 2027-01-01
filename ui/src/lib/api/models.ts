// The model catalog of `GET /api/v1/server/models` (spec C38): the models of hosted
// providers with their limits, capabilities and reference prices, from a snapshot the
// server carries. It is advice for the Models section: the choices of a model field and the
// values that fill a model's unset options. Nothing here reads a network or writes a
// setting, and a model ID that the catalog lacks is as good as one it holds.

import { fieldInfo, getAt, pathString, type JsonObject, type SettingsKind } from '../settings';

/** Prices per million tokens. A rate the source leaves out is absent, never derived. */
type Rates = {
  inputPerMTok: number;
  outputPerMTok: number;
  cacheReadPerMTok?: number;
  cacheWritePerMTok?: number;
};

export type CatalogModel = {
  name: string;
  mode: 'chat' | 'embedding';
  releaseDate?: string;
  status?: 'beta' | 'deprecated';
  contextTokens?: number;
  maxInputTokens?: number;
  maxOutputTokens?: number;
  capabilities?: string[];
  pricing?: Rates & { tiers?: (Rates & { contextTokens: number })[] };
  /** Whether the prices can stand for a flat `pricing` block. */
  pricingStatus: 'complete' | 'incomplete' | 'unsupported' | 'unknown';
};

export type ModelCatalog = {
  formatVersion: number;
  source: string;
  snapshotRevision: string;
  retrievedAt: string;
  /** The official endpoints, and the catalog provider each one matches. */
  endpoints: { kind: string; endpoint: string; provider: string }[];
  providers: Record<string, { name: string; models: Record<string, CatalogModel> }>;
};

/** A model a field offers: one the configuration names, one of the catalog, or both. */
export type ModelChoice = { id: string; model?: CatalogModel };

const compact = new Intl.NumberFormat('en-US', { notation: 'compact', maximumFractionDigits: 2 });
const fmtTokens = (n: number) => compact.format(n);

const own = <T>(o: Record<string, T> | undefined, key: string): T | undefined =>
  o && Object.hasOwn(o, key) ? o[key] : undefined;

/** The catalog's record of a model, by its exact ID. */
export const catalogModel = (
  catalog: ModelCatalog | undefined,
  provider: string | undefined,
  id: string,
): CatalogModel | undefined =>
  provider === undefined ? undefined : own(own(catalog?.providers, provider)?.models, id);

/**
 * The catalog provider of an endpoint that is not saved yet, as the server matches those of
 * configured providers: the exact official endpoint, and nothing for a gateway.
 */
export function matchEndpoint(
  catalog: ModelCatalog | undefined,
  kind: string,
  endpoint: string,
): string | undefined {
  const text = endpoint.trim();
  if (/[@?#]/.test(text)) return undefined;
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    return undefined;
  }
  if (url.protocol !== 'https:') return undefined;
  const normalized = url.href.replace(/\/$/, '');
  return catalog?.endpoints.find((e) => e.kind === kind && e.endpoint === normalized)?.provider;
}

/** Whether a provider's `allowedModels` permit a model: any model when they are unset. */
export const permits = (allowed: unknown, id: string) =>
  !Array.isArray(allowed) || allowed.includes(id);

/**
 * The choices of a model field: the `known` models of the configuration in their order,
 * then the chat models of the catalog provider, current ones first and the newest first
 * among them. With `allowed`, only the models it lists, known ones included.
 */
export function modelChoices(
  catalog: ModelCatalog | undefined,
  provider: string | undefined,
  known: readonly string[],
  allowed?: unknown,
): ModelChoice[] {
  const models = (provider !== undefined && own(catalog?.providers, provider)?.models) || {};
  const late = (m: CatalogModel) => (m.status === 'deprecated' ? 1 : 0);
  const rest = Object.entries(models)
    .filter(([id, m]) => m.mode === 'chat' && !known.includes(id))
    .filter(([id]) => permits(allowed, id))
    .sort(
      ([a, x], [b, y]) =>
        late(x) - late(y) ||
        (y.releaseDate ?? '').localeCompare(x.releaseDate ?? '') ||
        a.localeCompare(b),
    );
  return [
    ...known.filter((id) => permits(allowed, id)).map((id) => ({ id, model: own(models, id) })),
    ...rest.map(([id, model]) => ({ id, model })),
  ];
}

/** The choices that hold every word of `typed` in their ID, name, status or capabilities. */
export function filterChoices(choices: readonly ModelChoice[], typed: string): ModelChoice[] {
  const words = typed.toLowerCase().split(/\s+/).filter(Boolean);
  return choices.filter(({ id, model }) => {
    const text = [id, model?.name, model?.status, ...(model?.capabilities ?? [])]
      .join(' ')
      .toLowerCase();
    return words.every((w) => text.includes(w));
  });
}

/** A model's limits in a line, such as `1M context · 128K output`. */
export const limitsText = (m: CatalogModel) =>
  [
    m.contextTokens && `${fmtTokens(m.contextTokens)} context`,
    m.maxInputTokens && `${fmtTokens(m.maxInputTokens)} input`,
    m.maxOutputTokens && `${fmtTokens(m.maxOutputTokens)} output`,
  ]
    .filter(Boolean)
    .join(' · ');

/** A model's reference prices in a line, or null without any. */
export function priceText(m: CatalogModel): string | null {
  if (!m.pricing) return null;
  const { inputPerMTok, outputPerMTok, tiers } = m.pricing;
  const from = tiers?.length ? Math.min(...tiers.map((t) => t.contextTokens)) : null;
  return (
    `$${inputPerMTok} in / $${outputPerMTok} out per 1M tokens` +
    (from === null ? '' : `, other rates for prompts around ${fmtTokens(from)} and larger`)
  );
}

/** What the catalog can fill into a model's options. */
export type CatalogFill = {
  /** The limits that are unset and not locked. */
  limits: JsonObject;
  /** The reference prices as a whole `pricing` block, when they can be one. */
  pricing?: JsonObject;
  /** Why unset prices cannot be filled. */
  pricingNote?: string;
};

const LIMITS = ['contextTokens', 'maxOutputTokens'] as const;

/**
 * The values of `record` for the options of `model` that neither its `entry`, the
 * configuration below it nor the provider's defaults set and that no lock covers. `entry` and
 * `effective` are those of the form, unsaved changes included, and `k` gives the locks and the
 * declared layer. An option cleared in `entry` falls back to its declared value, which counts
 * as set, since a fill would override it. Prices fill a model without any price, and only as
 * a whole block: an operator's block is never completed from the catalog, and prices that are
 * tiered or lack a cache rate the provider bills are not offered.
 */
export function catalogFill(
  k: SettingsKind,
  effective: JsonObject,
  provider: string,
  model: string,
  entry: JsonObject,
  record: CatalogModel,
): CatalogFill {
  const defaults = ((effective.providers as JsonObject | undefined)?.[provider] ??
    {}) as JsonObject;
  const open = (member: string) => {
    const path = ['providers', provider, 'models', model, member];
    if (entry[member] !== undefined || defaults[member] !== undefined) return false;
    if (getAt(effective, path) !== undefined) return false;
    // while another option of the map does not read, `effective` holds the form's map, which
    // lacks the declared values; a runtime `null` is what removes one of those
    if (getAt(k.declared, path) !== undefined && getAt(k.runtime, path) !== null) return false;
    const f = fieldInfo(k, pathString(path));
    return !f.locked && !f.partlyLocked;
  };
  const limits: JsonObject = {};
  for (const m of LIMITS) if (record[m] !== undefined && open(m)) limits[m] = record[m];
  if (!open('pricing') || record.pricingStatus === 'unknown' || !record.pricing) return { limits };
  if (record.pricingStatus === 'unsupported')
    return { limits, pricingNote: 'The prices depend on the size of the prompt.' };
  if (record.pricingStatus === 'incomplete')
    return { limits, pricingNote: 'The catalog lacks a price for prompt cache reads or writes.' };
  const caching = defaults.promptCaching as JsonObject | undefined;
  if (defaults.kind === 'anthropic' && caching?.enabled !== false && caching?.ttl === '1h')
    return { limits, pricingNote: 'The catalog lacks the price of 1-hour prompt cache writes.' };
  const { inputPerMTok, outputPerMTok, cacheReadPerMTok, cacheWritePerMTok } = record.pricing;
  return { limits, pricing: { inputPerMTok, outputPerMTok, cacheWritePerMTok, cacheReadPerMTok } };
}
