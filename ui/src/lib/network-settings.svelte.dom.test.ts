// The Network and Registries sections of the server page: the switches, their locks, and the
// writes each change makes.

import { flushSync, mount, unmount, type Component } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import OutboundSettings from './components/OutboundSettings.svelte';
import RegistriesSettings from './components/RegistriesSettings.svelte';
import type { JsonObject } from './settings';

vi.mock('$lib/api', async (original) => ({
  ...(await original<typeof import('./api')>()),
  cachedServerInfo: async () => {
    const methods = { PATCH: { writable } };
    return {
      capabilities: {
        config: { serverSettings: { outbound: { methods }, registries: { methods } } },
      },
    };
  },
}));

const DEFAULT = 'https://lov.example/api';
let writable = true;
let locked: string[] = [];
let runtime: JsonObject = {};
/** What the server answers about runtime settings that it cannot read, or null. */
let invalid: string | null = null;
let writes: { method: string; url: string; etag: string | null; body: unknown }[] = [];
let app: ReturnType<typeof mount> | undefined;

/** The kind at `url` over the runtime layer of the test. */
function kind(url: string) {
  const mine = (runtime.registries as Record<string, JsonObject> | undefined) ?? {};
  const outbound = url.includes('/settings/outbound');
  return {
    scope: 'server',
    kind: outbound ? 'outbound' : 'registries',
    effective: outbound
      ? { disabled: false, ...runtime }
      : {
          registries: {
            core: { kind: 'bundled', title: 'Core vocabularies' },
            ...mine,
            lov: { kind: 'lov', title: 'LOV', endpoint: DEFAULT, ...mine.lov },
          },
        },
    declared: {},
    runtime,
    sources: {},
    locked,
    overridden: [],
    overrides: [],
    status: outbound && invalid ? { valid: false, error: invalid } : { valid: true },
    etag: '"e1"',
  };
}

const isObject = (v: unknown): v is JsonObject => typeof v === 'object' && v !== null;

/** `patch` over `base`, as the server merges it. */
function merged(base: JsonObject, patch: JsonObject): JsonObject {
  const out = { ...base };
  for (const [k, v] of Object.entries(patch)) {
    const old = out[k];
    out[k] = isObject(v) ? merged(isObject(old) ? old : {}, v) : v;
  }
  return out;
}

/** The layer after a reset of `field`, or of everything. */
function without(base: JsonObject, field: string | null): JsonObject {
  if (!field) return {};
  const [head, ...rest] = field.split('.');
  const { [head]: old, ...others } = base;
  if (!rest.length || !isObject(old)) return others;
  const left = without(old, rest.join('.'));
  return Object.keys(left).length ? { ...others, [head]: left } : others;
}

beforeEach(() => {
  writable = true;
  locked = [];
  runtime = {};
  invalid = null;
  writes = [];
  vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
    const method = init.method ?? 'GET';
    if (method !== 'GET')
      writes.push({
        method,
        url,
        etag: new Headers(init.headers).get('If-Match'),
        body: init.body ? JSON.parse(String(init.body)) : undefined,
      });
    if (method === 'PATCH') runtime = merged(runtime, JSON.parse(String(init.body)));
    if (method === 'DELETE') {
      runtime = without(runtime, new URL(url, 'http://localhost').searchParams.get('field'));
      invalid = null;
    }
    const body = url.includes('/settings/')
      ? kind(url)
      : {
          registries: [
            { name: 'core', title: 'Core vocabularies', kind: 'bundled', builtin: true },
            { name: 'lov', title: 'LOV', kind: 'lov', builtin: true, defaultEndpoint: DEFAULT },
          ],
        };
    return new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } });
  });
});

afterEach(async () => {
  if (app) await unmount(app);
  app = undefined;
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

const one = <T extends HTMLElement>(selector: string) => {
  const el = document.querySelector<T>(selector);
  if (!el) throw new Error(`no ${selector}`);
  return el;
};
const settled = (check: () => void) =>
  vi.waitFor(() => {
    flushSync();
    check();
  });
async function open(component: Component, control: string) {
  app = mount(component, { target: document.body });
  await settled(() => one(control));
  await settled(() => {
    if (writable && !locked.length) expect(one<HTMLInputElement>(control).disabled).toBe(false);
  });
}

it('turns the offline mode on, and back with a reset', async () => {
  await open(OutboundSettings, '#offline-mode');
  one('#offline-mode').click();
  await settled(() => expect(document.body.textContent).toContain('offline'));
  await settled(() => expect(one<HTMLInputElement>('#offline-mode').disabled).toBe(false));
  one('#offline-mode').click();
  await settled(() => expect(writes).toHaveLength(2));
  expect(writes).toEqual([
    {
      method: 'PATCH',
      url: '/api/v1/server/settings/outbound',
      etag: '"e1"',
      body: { disabled: true },
    },
    {
      method: 'DELETE',
      url: '/api/v1/server/settings/outbound?field=disabled',
      etag: '"e1"',
      body: undefined,
    },
  ]);
});

it('shows a switch that the configuration locks without a way to change it', async () => {
  locked = ['disabled'];
  await open(OutboundSettings, '#offline-mode');
  await settled(() =>
    expect(one('[data-testid="network-section"]').textContent).toMatch(/locked/i),
  );
  expect(one<HTMLInputElement>('#offline-mode').disabled).toBe(true);
});

it('points a registry at a mirror and returns to the public address', async () => {
  await open(RegistriesSettings, '[aria-label="Browse LOV"]');
  one('[aria-label="Change the endpoint of LOV"]').click();
  flushSync();
  const input = one<HTMLInputElement>('[aria-label="Endpoint of LOV"]');
  input.value = 'https://mirror.example/lov';
  input.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
  one('[data-registry="lov"] button[type="submit"]').click();
  await settled(() => expect(one('[data-registry="lov"]').textContent).toContain('mirror'));
  expect(writes[0].body).toEqual({
    registries: { lov: { endpoint: 'https://mirror.example/lov' } },
  });

  const reset = [...document.querySelectorAll<HTMLElement>('[data-registry="lov"] button')].find(
    (b) => /reset/i.test(b.textContent ?? ''),
  );
  reset?.click();
  await settled(() => expect(writes).toHaveLength(2));
  expect(writes[1]).toMatchObject({
    method: 'DELETE',
    url: '/api/v1/server/settings/registries?field=registries.lov.endpoint',
  });
  await settled(() => expect(one('[data-registry="lov"]').textContent).toContain(DEFAULT));
});

it('turns a built-in registry off and never offers to remove it', async () => {
  await open(RegistriesSettings, '[aria-label="Browse LOV"]');
  one('[aria-label="Browse LOV"]').click();
  await settled(() => expect(writes).toHaveLength(1));
  expect(writes[0].body).toEqual({ registries: { lov: { enabled: false } } });
  expect(document.querySelector('[aria-label="Remove registry lov"]')).toBeNull();
});

it('is read-only on a server that refuses the change', async () => {
  writable = false;
  await open(RegistriesSettings, '[data-testid="registries-read-only"]');
  expect(one<HTMLInputElement>('[aria-label="Browse LOV"]').disabled).toBe(true);
  expect(one<HTMLButtonElement>('[aria-label="Change the endpoint of LOV"]').disabled).toBe(true);
});

it('says that the server is offline while its network settings are not valid', async () => {
  runtime = { disabled: false, proxy: 'x' };
  invalid = 'unknown field `proxy`';
  app = mount(OutboundSettings, { target: document.body });
  await settled(() => one('[data-testid="network-invalid"] button'));
  const section = one('[data-testid="network-section"]');
  // the switch says online, and the server enforces offline
  expect(one('.badge').textContent).toBe('offline');
  const warning = one('[data-testid="network-invalid"]');
  expect(warning.getAttribute('role')).toBe('alert');
  expect(warning.textContent).toContain('unknown field `proxy`');
  const box = one<HTMLInputElement>('#offline-mode');
  expect([box.checked, box.disabled]).toEqual([true, true]);

  one('[data-testid="network-invalid"] button').click();
  await settled(() => expect(section.querySelector('[data-testid="network-invalid"]')).toBeNull());
  expect(writes).toEqual([
    {
      method: 'DELETE',
      url: '/api/v1/server/settings/outbound',
      etag: '"e1"',
      body: undefined,
    },
  ]);
  expect(one('.badge').textContent).toBe('online');
  await settled(() => {
    const now = one<HTMLInputElement>('#offline-mode');
    expect([now.checked, now.disabled]).toEqual([false, false]);
  });
});

it('offers no repair of invalid network settings to a reader', async () => {
  writable = false;
  runtime = { disabled: 'no' };
  invalid = 'invalid type: string "no", expected a boolean';
  app = mount(OutboundSettings, { target: document.body });
  await settled(() => one('[data-testid="network-invalid"]'));
  expect(one('.badge').textContent).toBe('offline');
  expect(document.querySelector('[data-testid="network-invalid"] button')).toBeNull();
});

const byText = (text: string) =>
  [...document.querySelectorAll<HTMLButtonElement>('button')].find(
    (b) => b.textContent?.trim() === text,
  );
function fill(label: string, value: string) {
  const field = [...document.querySelectorAll('label')].find((l) =>
    l.textContent?.trim().startsWith(label),
  );
  const input = field?.querySelector('input');
  if (!input) throw new Error(`no field ${label}`);
  input.value = value;
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

it('adds, edits and removes a registry that only the runtime settings have', async () => {
  await open(RegistriesSettings, '[aria-label="Browse LOV"]');
  byText('Add registry')!.click();
  flushSync();
  fill('Name', 'mine');
  fill('Endpoint', 'https://portal.example');
  flushSync();
  one('form button[type="submit"]').click();
  const row = '[data-registry="mine"]';
  await settled(() => one(row));
  expect(writes[0]).toMatchObject({
    method: 'PATCH',
    body: { registries: { mine: { kind: 'ontoportal', endpoint: 'https://portal.example' } } },
  });
  // no address remains without this one, so a reset would leave an entry that is not valid
  const resets = () =>
    [...document.querySelectorAll(`${row} .endpoint button`)].filter((b) =>
      /reset|default|config/i.test(b.textContent ?? ''),
    );
  expect(resets()).toEqual([]);

  await settled(() =>
    expect(one<HTMLButtonElement>('[aria-label="Change the endpoint of mine"]').disabled).toBe(
      false,
    ),
  );
  one('[aria-label="Change the endpoint of mine"]').click();
  flushSync();
  const input = one<HTMLInputElement>('[aria-label="Endpoint of mine"]');
  input.value = 'https://other.example';
  input.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
  one(`${row} button[type="submit"]`).click();
  await settled(() => expect(one(row).textContent).toContain('https://other.example'));
  expect(writes[1]).toMatchObject({
    method: 'PATCH',
    body: { registries: { mine: { endpoint: 'https://other.example' } } },
  });
  expect(resets()).toEqual([]);

  await settled(() =>
    expect(one<HTMLButtonElement>('[aria-label="Remove registry mine"]').disabled).toBe(false),
  );
  one('[aria-label="Remove registry mine"]').click();
  flushSync();
  one('dialog[open] .btn.danger').click();
  await settled(() => expect(document.querySelector(row)).toBeNull());
  expect(writes[2]).toMatchObject({
    method: 'DELETE',
    url: '/api/v1/server/settings/registries?field=registries.mine',
  });
});

it('offers no new registry while the configuration locks the whole map', async () => {
  locked = ['registries'];
  await open(RegistriesSettings, '[data-testid="registries-locked"]');
  // the policy is known by then, so nothing but the lock holds the button
  await settled(() => expect(one('[data-registry="lov"]').textContent).toMatch(/locked/i));
  await new Promise((done) => setTimeout(done, 20));
  flushSync();
  const add = byText('Add registry')!;
  expect(document.querySelector('[data-testid="registries-read-only"]')).toBeNull();
  expect(add.disabled).toBe(true);
  expect(add.title).toContain('locks');
  expect(one<HTMLButtonElement>('[aria-label="Change the endpoint of LOV"]').disabled).toBe(true);
  expect(one<HTMLInputElement>('[aria-label="Browse LOV"]').disabled).toBe(true);
});
