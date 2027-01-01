// The Models section over the bundled catalog (spec C38 §4.4): the picker, the fill action
// with its locks and `If-Match`, and the read-only state of a locked configuration.

import { readFileSync } from 'node:fs';
import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import ModelsSettings from './components/ModelsSettings.svelte';
import type { JsonObject } from './settings';

const policy = vi.hoisted(() => ({ writable: true }));
vi.mock('$lib/api', async (original) => ({
  ...(await original<typeof import('./api')>()),
  cachedServerInfo: async () => ({
    capabilities: {
      config: { serverSettings: { models: { methods: { PATCH: { writable: policy.writable } } } } },
    },
  }),
}));

const bundled = JSON.parse(
  readFileSync('../crates/sparkles-runtime/src/models/catalog/bundled.json', 'utf8'),
);
const MODEL = 'claude-opus-5-5';
const record = bundled.providers.anthropic.models[MODEL];

let locked: string[] = [];
let requests: { method: string; url: string; headers: Headers; body: string }[] = [];
let app: ReturnType<typeof mount> | undefined;

function status() {
  const catalog = structuredClone(bundled);
  catalog.endpoints = [];
  for (const p of Object.values<{ models: Record<string, JsonObject> }>(catalog.providers))
    for (const m of Object.values(p.models)) {
      m.mode ??= 'chat';
      m.pricingStatus = 'complete';
    }
  const provider = (name: string, catalogProvider?: string) => ({
    name,
    kind: 'anthropic',
    endpoint: 'https://x.example',
    status: 'ok',
    models: [{ name: 'claude-opus-4-5' }],
    catalogProvider,
  });
  return {
    configured: true,
    providers: [provider('claude', 'anthropic'), provider('gateway')],
    roles: {},
    catalog,
  };
}

function kind() {
  const p = { kind: 'anthropic', endpoint: 'https://x.example' };
  const layer = {
    providers: {
      claude: { ...p, models: { [MODEL]: { structuredOutput: 'auto' } } },
      gateway: p,
    },
    roles: {
      draft: [
        { provider: 'claude', model: '' },
        { provider: 'gateway', model: '' },
      ],
    },
  };
  return {
    kind: 'models',
    effective: layer,
    declared: layer,
    runtime: {},
    sources: {},
    locked,
    overridden: [],
    overrides: [],
    status: { valid: true },
    etag: '"m1"',
  };
}

beforeEach(() => {
  policy.writable = true;
  locked = [];
  requests = [];
  vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
    const method = init.method ?? 'GET';
    requests.push({ method, url, headers: new Headers(init.headers), body: String(init.body) });
    const body = url.endsWith('/secrets')
      ? { secrets: [] }
      : url.endsWith('/settings/models')
        ? kind()
        : status();
    return new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } });
  });
});

afterEach(async () => {
  if (app) await unmount(app);
  app = undefined;
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

async function open() {
  app = mount(ModelsSettings, { target: document.body });
  await vi.waitFor(() => {
    flushSync();
    expect(document.querySelector('[data-testid="catalog-facts"]')).toBeTruthy();
  });
  await tick();
}

const one = <T extends HTMLElement>(selector: string) => {
  const el = document.querySelector<T>(selector);
  if (!el) throw new Error(`no ${selector}`);
  return el;
};
const row = (field: string) => `[data-field="${field}"]`;
const fillButton = () => one<HTMLButtonElement>(`[aria-label="Fill unset fields of ${MODEL}"]`);
const options = () => [...document.querySelectorAll<HTMLElement>('[role="option"]')];
const key = (el: HTMLElement, k: string) => {
  el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
  flushSync();
};
const typeIn = (el: HTMLInputElement, text: string) => {
  el.value = text;
  el.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
};

it('offers the catalog in a searchable picker and keeps a custom ID', async () => {
  await open();
  const [claude, gateway] = document.querySelectorAll<HTMLInputElement>(
    `${row('roles.draft')} .members > :nth-child(2) input`,
  );
  // the provider without a catalog match keeps its datalist
  expect(gateway.getAttribute('role')).toBeNull();
  expect(gateway.getAttribute('list')).toBeTruthy();

  claude.dispatchEvent(new Event('focus'));
  flushSync();
  const all = options();
  expect(all.length).toBeGreaterThan(10);
  expect(all.find((o) => o.textContent?.includes(MODEL))?.textContent).toContain('1M context');
  typeIn(claude, 'opus 5.5');
  expect(options()).toHaveLength(1);
  key(claude, 'ArrowDown');
  key(claude, 'Enter');
  expect(claude.value).toBe(MODEL);
  expect(options()).toHaveLength(0);

  typeIn(claude, 'my-own-model');
  expect(options()).toHaveLength(0);
  expect(claude.value).toBe('my-own-model');
  // nothing was asked of any other host
  expect(requests.every((r) => r.url.startsWith('/') && r.method === 'GET')).toBe(true);
});

it('fills only unset, unlocked options and saves them with If-Match', async () => {
  locked = [`providers.claude.models.${MODEL}.contextTokens`];
  await open();
  expect(fillButton().disabled).toBe(false);
  fillButton().click();
  flushSync();
  // the change is in the form, and the action has nothing left to fill
  expect(requests.some((r) => r.method !== 'GET')).toBe(false);
  expect(fillButton().disabled).toBe(true);
  one<HTMLFormElement>('form[aria-label="Model configuration settings form"]').requestSubmit();
  await vi.waitFor(() => expect(requests.some((r) => r.method === 'PATCH')).toBe(true));
  const patch = requests.find((r) => r.method === 'PATCH');
  expect(patch?.headers.get('If-Match')).toBe('"m1"');
  expect(JSON.parse(patch?.body ?? '')).toEqual({
    providers: {
      claude: { models: { [MODEL]: { maxOutputTokens: record.maxOutputTokens } } },
    },
  });
});

it('fills the reference prices only when asked', async () => {
  await open();
  one<HTMLInputElement>('[data-testid="catalog-facts"] input[type="checkbox"]').click();
  flushSync();
  fillButton().click();
  flushSync();
  const price = [...document.querySelectorAll<HTMLInputElement>('.entry-field')].find((f) =>
    f.textContent?.includes('Input price'),
  );
  expect(price?.querySelector('input')?.value).toBe(String(record.pricing.inputPerMTok));
});

it('is read-only under a lock of the provider and when the server refuses changes', async () => {
  locked = ['providers.claude'];
  await open();
  expect(fillButton().disabled).toBe(true);
  expect(one<HTMLInputElement>(`${row('providers.claude.models')} input`).disabled).toBe(true);
  expect(document.querySelector('[data-testid="models-read-only"]')).toBeNull();

  if (app) await unmount(app);
  locked = [];
  policy.writable = false;
  await open();
  expect(one('[data-testid="models-read-only"]').textContent).toContain('read-only');
  expect(fillButton().disabled).toBe(true);
  for (const b of document.querySelectorAll<HTMLButtonElement>('button'))
    if (/Add provider|Remove provider/.test(b.textContent + (b.ariaLabel ?? '')))
      expect(b.disabled).toBe(true);
  const controls = one('form[aria-label="Model configuration settings form"]').querySelectorAll<
    HTMLInputElement | HTMLSelectElement
  >('input, select');
  expect([...controls].every((c) => c.disabled)).toBe(true);
});
