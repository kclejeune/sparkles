import { describe, expect, it } from 'vitest';
import {
  endpointProblem,
  fieldWrite,
  newRegistryPatch,
  registryPath,
  registryRows,
} from './registries-settings';
import type { JsonObject, SettingsKind } from './settings';
import type { SourceRegistries } from './sources-api';

const kindOf = (over: Partial<SettingsKind>): SettingsKind => ({
  scope: 'server',
  kind: 'registries',
  effective: {},
  declared: {},
  runtime: {},
  sources: {},
  locked: [],
  overridden: [],
  status: { valid: true },
  etag: '"1"',
  ...over,
});

const listed = {
  registries: [
    { name: 'core', title: 'Core', kind: 'bundled', enabled: true, builtin: true },
    {
      name: 'lov',
      title: 'LOV',
      kind: 'lov',
      enabled: true,
      builtin: true,
      endpoint: 'https://mirror.example/api',
      defaultEndpoint: 'https://lov.example/api',
    },
  ],
} as unknown as SourceRegistries;

describe('fieldWrite', () => {
  const path = registryPath('lov', 'enabled');

  it('patches a value that differs from the configuration', () => {
    expect(fieldWrite(kindOf({}), path, false, true)).toEqual({
      patch: { registries: { lov: { enabled: false } } },
    });
  });

  it('removes the runtime value that a change back makes redundant', () => {
    const runtime: JsonObject = { registries: { lov: { enabled: false } } };
    const k = kindOf({ runtime, effective: runtime, sources: { [path]: 'runtime' } });
    expect(fieldWrite(k, path, true, true)).toEqual({ reset: path });
    // the configuration turns the registry off, so turning it on is a value of its own
    const declared = { registries: { lov: { enabled: false } } };
    expect(fieldWrite({ ...k, declared }, path, true, true)).toEqual({
      patch: { registries: { lov: { enabled: true } } },
    });
  });
});

describe('registryRows', () => {
  const registries = {
    mine: { kind: 'ontoportal', endpoint: 'https://data.example/', title: 'Mine' },
    declared: { kind: 'zenodo', endpoint: 'https://zenodo.example/', title: 'Declared' },
    lov: { kind: 'lov', endpoint: 'https://mirror.example/api', title: 'LOV', enabled: false },
    core: { kind: 'bundled', title: 'Core' },
  };
  const k = kindOf({
    effective: { registries },
    declared: { registries: { declared: registries.declared } },
    runtime: { registries: { mine: registries.mine } },
  });

  it('puts the bundled and the built-in registries first', () => {
    const rows = registryRows(k, listed);
    expect(rows.map((r) => r.name)).toEqual(['core', 'lov', 'declared', 'mine']);
    expect(rows[1]).toMatchObject({
      enabled: false,
      endpoint: 'https://mirror.example/api',
      defaultEndpoint: 'https://lov.example/api',
    });
  });

  it('removes only what the runtime layer added', () => {
    const removable = (listing: SourceRegistries | null) =>
      registryRows(k, listing)
        .filter((r) => r.removable)
        .map((r) => r.name);
    expect(removable(listed)).toEqual(['mine']);
    // without the list, nothing says which registries are built in
    expect(removable(null)).toEqual([]);
  });
});

describe('newRegistryPatch', () => {
  const input = {
    name: ' portal ',
    title: '',
    kind: 'ontoportal',
    endpoint: ' https://data.example ',
  };

  it('makes the patch that adds the registry', () => {
    expect(newRegistryPatch(['lov'], input)).toEqual({
      patch: { registries: { portal: { kind: 'ontoportal', endpoint: 'https://data.example' } } },
    });
  });

  it.each([
    [{ name: 'a b' }, /A name has/],
    [{ name: 'lov' }, /already exists/],
    [{ kind: 'bundled' }, /Choose a type/],
    [{ endpoint: 'nope' }, /valid endpoint/],
  ])('refuses %j', (over, message) => {
    const made = newRegistryPatch(['lov'], { ...input, ...over });
    expect('error' in made && made.error).toMatch(message);
  });
});

it('refuses endpoints that the server would refuse', () => {
  expect(endpointProblem('http://127.0.0.1:8080/api')).toBeNull();
  for (const bad of ['ftp://x.example', 'https://u:p@x.example', 'https://x.example/?key=1'])
    expect(endpointProblem(bad)).not.toBeNull();
});
