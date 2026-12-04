import { describe, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import type { SecretInfo } from './models-settings';
import { buildSecretFields, entryLocked, removedEntries, runKindWrite } from './server-settings';
import type { SettingsKind } from './settings';

const sampleKind = (over: Partial<SettingsKind> = {}): SettingsKind => ({
  scope: 'server',
  kind: 'models',
  effective: { providers: { claude: { endpoint: 'https://api.anthropic.com' } } },
  declared: {
    providers: {
      claude: { endpoint: 'https://api.anthropic.com' },
      local: { endpoint: 'http://127.0.0.1:11434' },
    },
  },
  runtime: { providers: { local: null } },
  sources: { 'providers.claude.endpoint': 'locked' },
  locked: ['providers.claude.endpoint'],
  overridden: [],
  overrides: [
    {
      path: 'providers.local',
      declared: { endpoint: 'http://127.0.0.1:11434' },
      runtime: null,
    },
    { path: 'providers.claude.budget.tokensPerDay', declared: 100, runtime: 50 },
  ],
  status: { valid: true },
  etag: '"v1"',
  ...over,
});

describe('server-settings helpers', () => {
  it('lists removed declared entries and checks locked or partly-locked entries', () => {
    const k = sampleKind();
    expect(removedEntries(k, 'providers')).toEqual([{ name: 'local', path: 'providers.local' }]);
    expect(removedEntries(k, 'channels')).toEqual([]);
    expect(removedEntries(null, 'providers')).toEqual([]);

    expect(entryLocked(k, 'providers', 'claude')).toBe(true);
    expect(entryLocked(k, 'providers', 'local')).toBe(false);
    expect(entryLocked(null, 'providers', 'claude')).toBe(false);
  });

  it('builds a secret field adapter with explicit store mutation and reload', async () => {
    const secrets: SecretInfo[] = [
      {
        name: 'anthropic',
        source: 'declared',
        declared: true,
        locked: false,
        setAt: null,
        overridden: false,
        providers: ['claude'],
      },
    ];
    const put = vi.fn(async () => {});
    const afterStore = vi.fn(async () => {});
    const adapter = buildSecretFields(secrets, { noun: 'key', put, afterStore });

    expect(adapter.names).toEqual(['anthropic']);
    expect(adapter.state('anthropic')).toMatchObject({
      set: true,
      label: 'server config',
      locked: false,
    });
    expect(adapter.state('missing')).toBeNull();

    expect(await adapter.store('anthropic', 'sk-new')).toBe(true);
    expect(put).toHaveBeenCalledWith('anthropic', 'sk-new');
    expect(afterStore).toHaveBeenCalledTimes(1);

    const failing = buildSecretFields(secrets, {
      noun: 'value',
      put: async () => {
        throw new Error('denied');
      },
      afterStore,
    });
    expect(await failing.store('anthropic', 'sk-bad')).toBe(false);
    expect(afterStore).toHaveBeenCalledTimes(1);
  });

  it('runs settings writes with optimistic ETag recovery on 412 and preserves non-stale failures', async () => {
    const next = sampleKind({ etag: '"v2"' });
    const onSaved = vi.fn();
    const onStale = vi.fn(async () => {});

    const ok = await runKindWrite({
      etag: '"v1"',
      what: 'Saved',
      failed: 'Failed',
      staleTitle: 'Changed elsewhere',
      mutate: async (etag) => {
        expect(etag).toBe('"v1"');
        return next;
      },
      onSaved,
      onStale,
    });
    expect(ok).toBe(true);
    expect(onSaved).toHaveBeenCalledWith(next);
    expect(onStale).not.toHaveBeenCalled();

    const stale = await runKindWrite({
      etag: '"v1"',
      what: 'Saved',
      failed: 'Failed',
      staleTitle: 'Changed elsewhere',
      mutate: async () => {
        throw new ApiError(412, 'stale', { code: 'precondition-failed' });
      },
      onSaved,
      onStale,
    });
    expect(stale).toBe(false);
    expect(onStale).toHaveBeenCalledTimes(1);

    const refused = await runKindWrite({
      etag: '"v1"',
      what: 'Saved',
      failed: 'Failed',
      staleTitle: 'Changed elsewhere',
      mutate: async () => {
        throw new ApiError(403, 'forbidden');
      },
      onSaved,
      onStale,
    });
    expect(refused).toBe(false);
    expect(onStale).toHaveBeenCalledTimes(1);
  });
});
