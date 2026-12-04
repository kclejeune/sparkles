import { describe, expect, it } from 'vitest';
import {
  Refused,
  at,
  buildSettingsKind,
  diff,
  effectiveLayer,
  keepRemovedDeclared,
  leaves,
  merge,
  parse,
  pathOf,
  prune,
  removeAt,
  setAt,
} from '../../mock/settings-layer.mjs';

describe('mock settings-layer helpers', () => {
  it('round-trips escaped dotted paths and reads/mutates nested objects', () => {
    const segs = ['routes', 'backup.overdue'];
    const encoded = pathOf(segs);
    expect(encoded).toBe('routes.backup\\.overdue');
    expect(parse(encoded)).toEqual(segs);

    const obj: Record<string, unknown> = {};
    setAt(obj, segs, ['pager']);
    expect(at(obj, segs)).toEqual(['pager']);
    removeAt(obj, segs);
    expect(at(obj, segs)).toBeUndefined();
    expect(prune(obj)).toEqual({});
  });

  it('computes RFC 7396 merge patches and diffs', () => {
    const base = { a: 1, b: { c: 2, d: 3 } };
    const next = merge(base, { b: { c: null, e: 4 } });
    expect(next).toEqual({ a: 1, b: { d: 3, e: 4 } });
    expect(diff(base, next)).toEqual({ b: { c: null, e: 4 } });
    expect(diff(base, base)).toBeUndefined();
  });

  it('builds effective layers and ServerSettingsKind payloads with locks and tombstones', () => {
    const declared = {
      channels: {
        phone: { type: 'ntfy', topic: 'ops' },
        ops: { type: 'webhook', url: 'https://hooks.example.org' },
      },
      routes: { 'backup.overdue': ['phone'] },
    };
    const defaults = { enabled: false, channels: {}, routes: {} };
    const locked = ['channels.phone', 'routes.backup\\.overdue'];

    // include conflicting runtime edits at locked paths so lock restoration is exercised
    const patch = {
      channels: { phone: { topic: 'overridden-attempt' }, ops: null },
      routes: { 'backup.overdue': ['ops'] },
      enabled: true,
    };
    const runtime = merge({}, patch) as Record<string, unknown>;
    keepRemovedDeclared(runtime, patch, declared, 'channels');

    const effective = effectiveLayer({
      base: merge(defaults, declared) as Record<string, unknown>,
      declared,
      locked,
      runtime,
    });
    const channels = effective.channels as Record<string, unknown>;
    const routes = effective.routes as Record<string, unknown>;
    expect(channels.ops).toBeUndefined();
    expect(channels.phone).toEqual({ type: 'ntfy', topic: 'ops' });
    expect(routes['backup.overdue']).toEqual(['phone']);

    const payload = buildSettingsKind({
      kind: 'notifications',
      effective,
      declared,
      runtime,
      locked,
      version: 3,
      check: () => {},
      fallbackSource: 'default',
      removedSection: 'channels',
      skipLockedOverrides: true,
    });

    expect(payload.etag).toBe('"mock-notifications-3"');
    expect(payload.sources['channels.phone.topic']).toBe('locked');
    expect(payload.sources['routes.backup\\.overdue']).toBe('locked');
    expect(payload.sources.enabled).toBe('runtime');
    expect(payload.overrides).toEqual([
      {
        path: 'channels.phone.topic',
        declared: 'ops',
        runtime: 'overridden-attempt',
      },
      {
        path: 'channels.ops',
        declared: { type: 'webhook', url: 'https://hooks.example.org' },
        runtime: null,
      },
    ]);
    expect(payload.status).toEqual({ valid: true });
  });

  it('supports custom leaf stopping and surfaces Refused validation errors in status', () => {
    const obj = { roles: { draft: { provider: 'a', model: 'm' } } };
    expect(leaves(obj)).toEqual([
      ['roles', 'draft', 'provider'],
      ['roles', 'draft', 'model'],
    ]);
    expect(
      leaves(obj, [], (_v: unknown, base: string[]) => base.length === 2 && base[0] === 'roles'),
    ).toEqual([['roles', 'draft']]);

    const payload = buildSettingsKind({
      kind: 'models',
      effective: { providers: {} },
      declared: { providers: {} },
      runtime: {},
      locked: [],
      version: 1,
      check: () => {
        throw new Refused('providers.a', 'bad provider');
      },
      fallbackSource: 'declared',
      removedSection: 'providers',
    });
    expect(payload.status).toEqual({ valid: false, error: 'bad provider' });
  });
});
