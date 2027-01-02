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
            lov: { kind: 'lov', title: 'LOV', endpoint: DEFAULT, ...mine.lov },
          },
        },
    declared: {},
    runtime,
    sources: {},
    locked,
    overridden: [],
    overrides: [],
    status: { valid: true },
    etag: '"e1"',
  };
}

beforeEach(() => {
  writable = true;
  locked = [];
  runtime = {};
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
    if (method === 'PATCH') runtime = JSON.parse(String(init.body));
    if (method === 'DELETE') runtime = {};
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
