import { describe, expect, it } from 'vitest';
import {
  catalogFill,
  catalogModel,
  filterChoices,
  limitsText,
  matchEndpoint,
  modelChoices,
  priceText,
  type CatalogModel,
  type ModelCatalog,
} from './api/models';
import {
  draftEffective,
  formState,
  locksBelow,
  type FieldDef,
  type JsonObject,
  type SettingsKind,
} from './settings';

const flat = {
  inputPerMTok: 4,
  outputPerMTok: 20,
  cacheReadPerMTok: 0.2,
  cacheWritePerMTok: 5,
};
const opus: CatalogModel = {
  name: 'Opus',
  mode: 'chat',
  releaseDate: '2026-12-21',
  contextTokens: 1_000_000,
  maxOutputTokens: 128_000,
  capabilities: ['reasoning', 'tools'],
  pricing: flat,
  pricingStatus: 'complete',
};
const catalog: ModelCatalog = {
  formatVersion: 1,
  source: 'test',
  snapshotRevision: 'r1',
  retrievedAt: '2027-01-01T00:00:00Z',
  endpoints: [
    { kind: 'anthropic', endpoint: 'https://api.anthropic.com', provider: 'anthropic' },
    { kind: 'openai', endpoint: 'https://api.openai.com/v1', provider: 'openai' },
  ],
  providers: {
    anthropic: {
      name: 'Anthropic',
      models: {
        old: { ...opus, name: 'Old', releaseDate: '2027-01-01', status: 'deprecated' },
        mid: { ...opus, name: 'Mid', releaseDate: '2026-01-01' },
        opus,
        vectors: { name: 'V', mode: 'embedding', pricingStatus: 'unknown' },
      },
    },
  },
};

const kind = (provider: JsonObject = {}, locked: string[] = []): SettingsKind => {
  const providers = { claude: { kind: 'anthropic', ...provider } };
  return {
    kind: 'models',
    effective: { providers },
    declared: {},
    runtime: { providers },
    sources: {},
    locked,
    overridden: [],
    status: { valid: true },
    etag: '"1"',
  };
};

describe('the endpoint of the Add form', () => {
  it.each([
    ['anthropic', 'https://api.anthropic.com', 'anthropic'],
    ['anthropic', ' HTTPS://API.Anthropic.com:443/ ', 'anthropic'],
    ['openai', 'https://api.openai.com/v1/', 'openai'],
    ['openai', 'http://api.openai.com/v1', undefined],
    ['openai', 'https://api.openai.com', undefined],
    ['openai', 'https://api.openai.com/v1//', undefined],
    ['openai', 'https://api.openai.com/proxy/v1', undefined],
    ['openai', 'https://@api.openai.com/v1', undefined],
    ['openai', 'https://api.openai.com/v1?', undefined],
    ['openai', 'https://gateway.example/v1', undefined],
    ['ollama', 'https://api.openai.com/v1', undefined],
    ['openai', 'not a url', undefined],
  ])('matches %s %s as the server does', (k, endpoint, want) => {
    expect(matchEndpoint(catalog, k, endpoint)).toBe(want);
    expect(matchEndpoint(undefined, k, endpoint)).toBeUndefined();
  });
});

describe('the choices of a model field', () => {
  const ids = (c: { id: string }[]) => c.map((x) => x.id);

  it('keeps the configured models first, then current catalog models by date', () => {
    const c = modelChoices(catalog, 'anthropic', ['custom', 'mid']);
    expect(ids(c)).toEqual(['custom', 'mid', 'opus', 'old']);
    expect(c[0].model).toBeUndefined();
    expect(c[1].model?.name).toBe('Mid');
  });

  it('offers only catalog models that the allowed models list', () => {
    expect(ids(modelChoices(catalog, 'anthropic', [], ['opus', 'x']))).toEqual(['opus']);
    expect(ids(modelChoices(catalog, 'anthropic', [], []))).toEqual([]);
  });

  it('leaves out configured models that the allowed models do not list', () => {
    const known = ['custom', 'mid'];
    expect(ids(modelChoices(catalog, 'anthropic', known, ['opus', 'mid']))).toEqual([
      'mid',
      'opus',
    ]);
    expect(ids(modelChoices(catalog, 'anthropic', known, []))).toEqual([]);
    expect(ids(modelChoices(undefined, undefined, known, ['custom']))).toEqual(['custom']);
  });

  it('leaves the known models of an unmatched provider alone', () => {
    expect(ids(modelChoices(catalog, undefined, ['a']))).toEqual(['a']);
    expect(ids(modelChoices(undefined, 'anthropic', ['a']))).toEqual(['a']);
    expect(ids(modelChoices(catalog, 'constructor', ['a']))).toEqual(['a']);
  });

  it('looks a model up by its exact ID', () => {
    expect(catalogModel(catalog, 'anthropic', 'opus')).toBe(opus);
    for (const id of ['Opus', 'opus ', 'constructor'])
      expect(catalogModel(catalog, 'anthropic', id)).toBeUndefined();
    expect(catalogModel(catalog, undefined, 'opus')).toBeUndefined();
  });

  it('filters by every word, over names, states and capabilities', () => {
    const all = modelChoices(catalog, 'anthropic', []);
    expect(ids(filterChoices(all, ''))).toHaveLength(3);
    expect(ids(filterChoices(all, 'DEPRECATED reasoning'))).toEqual(['old']);
    expect(filterChoices(all, 'nothing')).toEqual([]);
  });
});

it('describes limits and prices', () => {
  expect(limitsText({ ...opus, contextTokens: 1_050_000, maxInputTokens: 922_000 })).toBe(
    '1.05M context · 922K input · 128K output',
  );
  expect(priceText(opus)).toBe('$4 in / $20 out per 1M tokens');
  const tiers = [{ ...flat, contextTokens: 272_000 }];
  expect(priceText({ ...opus, pricing: { ...flat, tiers } })).toContain('around 272K');
  expect(priceText({ ...opus, pricing: undefined })).toBeNull();
});

describe('filling unset options', () => {
  const fill = (k: SettingsKind, entry: JsonObject = {}, record = opus) =>
    catalogFill(k, k.effective, 'claude', 'claude-opus-5.6', entry, record);
  const at = (member: string) => `providers.claude.models.claude-opus-5\\.6${member}`;

  it('gives the limits, and the prices as one whole block', () => {
    expect(fill(kind())).toEqual({
      limits: { contextTokens: 1_000_000, maxOutputTokens: 128_000 },
      pricing: flat,
    });
  });

  it('skips what the entry or the provider sets, also to zero', () => {
    expect(fill(kind({ maxOutputTokens: 9 }), { contextTokens: 5 }).limits).toEqual({});
    for (const pricing of [{}, { inputPerMTok: 0 }]) {
      expect(fill(kind(), { pricing })).not.toHaveProperty('pricing');
      expect(fill(kind({ pricing }))).not.toHaveProperty('pricing');
    }
  });

  it('follows the configuration of the form and not the saved one', () => {
    const now = (saved: JsonObject, pending: JsonObject) =>
      catalogFill(kind(saved), kind(pending).effective, 'claude', 'opus', {}, opus);
    expect(now({}, { contextTokens: 5 }).limits).toEqual({ maxOutputTokens: 128_000 });
    expect(now({ contextTokens: 5 }, {}).limits).toHaveProperty('contextTokens');
    expect(now({}, { pricing: { inputPerMTok: 0 } })).not.toHaveProperty('pricing');
    expect(now({ pricing: { inputPerMTok: 0 } }, {}).pricing).toEqual(flat);
    expect(now({}, { promptCaching: { ttl: '1h' } }).pricingNote).toContain('1-hour');
    expect(now({ promptCaching: { ttl: '1h' } }, {}).pricing).toEqual(flat);
  });

  it('keeps a declared value that an option cleared in the form falls back to', () => {
    const model = 'claude-opus-5.6';
    const layer = (options: JsonObject): JsonObject => ({
      providers: { claude: { kind: 'anthropic', models: { [model]: options } } },
    });
    const declared = layer({ contextTokens: 5, pricing: { inputPerMTok: 1 } });
    const k = (runtime: JsonObject): SettingsKind => ({
      ...kind(),
      effective: declared,
      declared,
      runtime,
    });
    const cleared = { structuredOutput: 'auto' };
    const now = (effective: JsonObject, runtime: JsonObject = {}) =>
      catalogFill(k(runtime), effective, 'claude', model, cleared, opus);
    expect(now(declared)).toEqual({ limits: { maxOutputTokens: 128_000 } });
    // an option elsewhere in the map that does not read leaves the form's own map
    expect(now(layer(cleared))).toEqual({ limits: { maxOutputTokens: 128_000 } });
    // a runtime null removes the declared value, so nothing sets the option
    expect(now(layer(cleared), layer({ contextTokens: null })).limits).toEqual({
      contextTokens: 1_000_000,
      maxOutputTokens: 128_000,
    });
  });

  it('skips locked members, at, above and below the member', () => {
    expect(fill(kind({}, [at('.contextTokens')])).limits).toEqual({ maxOutputTokens: 128_000 });
    expect(fill(kind({}, [at('.pricing.inputPerMTok')]))).not.toHaveProperty('pricing');
    for (const lock of ['providers.claude', 'providers.claude.models', at('')])
      expect(fill(kind({}, [lock]))).toEqual({ limits: {} });
    // the lock of another model, whose name this one's starts with, is not its own
    expect(fill(kind({}, ['providers.claude.models.claude-opus-5'])).limits).not.toEqual({});
  });

  it('offers no price that is tiered, incomplete or lacks the 1-hour rate', () => {
    for (const pricingStatus of ['unsupported', 'incomplete'] as const) {
      const f = fill(kind(), {}, { ...opus, pricingStatus });
      expect(f).not.toHaveProperty('pricing');
      expect(f.pricingNote).toBeTruthy();
    }
    expect(fill(kind(), {}, { ...opus, pricingStatus: 'unknown' }).pricingNote).toBeUndefined();
    expect(fill(kind({ promptCaching: { ttl: '1h' } })).pricingNote).toContain('1-hour');
    expect(fill(kind({ promptCaching: { ttl: '1h', enabled: false } })).pricing).toEqual(flat);
  });
});

it('gives the effective object of a form, also where a field does not read', () => {
  const defs: FieldDef[] = [
    { path: 'providers.claude.contextTokens', label: 'Context', type: 'int', optional: true },
    { path: 'providers.claude.endpoint', label: 'Endpoint', type: 'text' },
    { path: 'providers.claude.allowedModels', label: 'Allowed', type: 'list', optional: true },
  ];
  const k = kind({ endpoint: 'https://a.example', allowedModels: ['a', 'b'] });
  const draft = (form: JsonObject) => {
    const s = formState(defs, k);
    for (const [member, v] of Object.entries(form)) s.form[`providers.claude.${member}`] = v;
    return (draftEffective(defs, k, s).providers as JsonObject).claude;
  };
  const saved = { kind: 'anthropic', endpoint: 'https://a.example', allowedModels: ['a', 'b'] };
  expect(draft({})).toEqual(saved);
  expect(draft({ contextTokens: '7' })).toEqual({ ...saved, contextTokens: 7 });
  // not a number, an emptied required field and a list with a blank entry
  expect(draft({ contextTokens: 'lots' })).toEqual({ ...saved, contextTokens: 'lots' });
  expect(draft({ endpoint: ' ' })).not.toHaveProperty('endpoint');
  expect(draft({ allowedModels: [' b ', ''] })).toEqual({ ...saved, allowedModels: ['b', ''] });
  expect((k.effective.providers as JsonObject).claude).toEqual(saved);
});

it('gives the locks below a field by their members', () => {
  const k = kind({}, [
    'providers.claude.models.claude-opus-5\\.6.pricing.inputPerMTok',
    'providers.claude.models.a',
    'providers.claude.models',
    'providers.claude',
    'providers.other.models.a',
  ]);
  expect(locksBelow(k, 'providers.claude.models')).toEqual([
    ['claude-opus-5.6', 'pricing', 'inputPerMTok'],
    ['a'],
  ]);
});
