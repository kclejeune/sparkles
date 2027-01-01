// The Models section over the bundled catalog (spec C38 §4.4): the picker, the fill action
// with its locks and `If-Match`, and the read-only state of a locked configuration.

import { readFileSync } from 'node:fs';
import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import ModelsSettings from './components/ModelsSettings.svelte';
import type { JsonObject } from './settings';

const policy = vi.hoisted(() => ({
  writable: true as boolean | undefined,
  /** What the answer waits for; a rejection fails it. */
  gate: Promise.resolve(),
  /** The age each read accepts from the cache; undefined is the default. */
  ages: [] as (number | undefined)[],
}));
vi.mock('$lib/api', async (original) => ({
  ...(await original<typeof import('./api')>()),
  cachedServerInfo: async (maxAgeMs?: number) => {
    policy.ages.push(maxAgeMs);
    // the answer is the one of the request, however long it takes
    const { gate, writable } = policy;
    await gate;
    return {
      capabilities: {
        config: { serverSettings: { models: { methods: { PATCH: { writable } } } } },
      },
    };
  },
}));

const bundled = JSON.parse(
  readFileSync('../crates/sparkles-runtime/src/models/catalog/bundled.json', 'utf8'),
);
const MODEL = 'claude-opus-5-5';
const record = bundled.providers.anthropic.models[MODEL];

let locked: string[] = [];
/** Changes the configuration of a test before the server answers it. */
let configure: (providers: Record<string, JsonObject>) => void = () => {};
let requests: { method: string; url: string; headers: Headers; body: string }[] = [];
let app: ReturnType<typeof mount> | undefined;

function status() {
  const catalog = structuredClone(bundled);
  catalog.endpoints = [
    { kind: 'anthropic', endpoint: 'https://api.anthropic.com', provider: 'anthropic' },
  ];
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
      claude: { ...p, models: { [MODEL]: { structuredOutput: 'auto' } } } as JsonObject,
      gateway: { ...p } as JsonObject,
    },
    roles: {
      draft: [
        { provider: 'claude', model: '' },
        { provider: 'gateway', model: '' },
      ],
    },
  };
  configure(layer.providers);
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
  policy.gate = Promise.resolve();
  policy.ages = [];
  locked = [];
  configure = () => {};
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

async function open(editable = policy.writable === true) {
  app = mount(ModelsSettings, { target: document.body });
  await vi.waitFor(() => {
    flushSync();
    expect(document.querySelector('[data-testid="catalog-facts"]')).toBeTruthy();
    if (editable) expect(form().querySelector<HTMLInputElement>('input')?.disabled).toBe(false);
  });
  await tick();
}

const one = <T extends HTMLElement>(selector: string) => {
  const el = document.querySelector<T>(selector);
  if (!el) throw new Error(`no ${selector}`);
  return el;
};
const row = (field: string) => `[data-field="${field}"]`;
const form = () => one<HTMLFormElement>('form[aria-label="Model configuration settings form"]');
const field = (path: string) =>
  one<HTMLInputElement & HTMLSelectElement>(`${row(path)} .control :is(input, select)`);
/** A control of the model's card, by its label. */
const option = (label: string) => {
  const f = [...document.querySelectorAll(`[data-entry="${MODEL}"] .entry-field`)].find((x) =>
    x.querySelector('label')?.textContent?.startsWith(label),
  );
  const el = f?.querySelector<HTMLInputElement>('input, select');
  if (!el) throw new Error(`no ${label}`);
  return el;
};
const facts = () => document.querySelector('[data-testid="catalog-facts"]');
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
  form().requestSubmit();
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
  await open(false);
  await vi.waitFor(() => {
    flushSync();
    expect(field('providers.gateway.endpoint').disabled).toBe(false);
  });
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
  const controls = form().querySelectorAll<HTMLInputElement | HTMLSelectElement>('input, select');
  expect([...controls].every((c) => c.disabled)).toBe(true);
});

it('fills by the unsaved defaults, prices and cache lifetime of the provider', async () => {
  await open();
  const filled = () => {
    fillButton().click();
    flushSync();
    return [option('Context tokens').value, option('Output tokens').value];
  };
  // text that is not a number is a value the form holds as well
  for (const typed of ['5000', 'lots']) {
    typeIn(field('providers.claude.contextTokens'), typed);
    expect(filled()).toEqual(['', String(record.maxOutputTokens)]);
    typeIn(option('Output tokens'), '');
  }
  expect(option('Context tokens').placeholder).toContain('lots');
  typeIn(field('providers.claude.contextTokens'), '');
  expect(filled()).toEqual([String(record.contextTokens), String(record.maxOutputTokens)]);

  const prices = () => !!facts()?.querySelector('input[type="checkbox"]');
  expect(prices()).toBe(true);
  typeIn(field('providers.claude.pricing.inputPerMTok'), '0');
  expect(prices()).toBe(false);
  typeIn(field('providers.claude.pricing.inputPerMTok'), '');
  expect(prices()).toBe(true);
  const ttl = field('providers.claude.promptCaching.ttl');
  ttl.value = '1h';
  ttl.dispatchEvent(new Event('change', { bubbles: true }));
  flushSync();
  expect(prices()).toBe(false);
  expect(facts()?.textContent).toContain('1-hour');
});

it('does not fill over the declared value that a cleared override falls back to', async () => {
  const answer = globalThis.fetch;
  vi.stubGlobal('fetch', async (url: string, init?: RequestInit) => {
    const res = await answer(url, init);
    if (!url.endsWith('/settings/models')) return res;
    const k = await res.json();
    const layer = (options: JsonObject) => ({
      providers: { claude: { models: { [MODEL]: options } } },
    });
    const at = (o: JsonObject) => {
      const next = structuredClone(k.effective);
      Object.assign(next.providers.claude.models[MODEL], o);
      return next;
    };
    const runtime = { contextTokens: 7, pricing: { inputPerMTok: 2 } };
    return new Response(
      JSON.stringify({
        ...k,
        effective: at(runtime),
        declared: at({ contextTokens: 5, pricing: { inputPerMTok: 1 } }),
        runtime: layer(runtime),
      }),
    );
  });
  await open();
  typeIn(option('Context tokens'), '');
  typeIn(option('Input price'), '');
  // also while another option of the same map does not read
  for (const output of ['lots', '']) {
    typeIn(option('Output tokens'), output);
    expect(facts()?.querySelector('input[type="checkbox"]')).toBeNull();
    fillButton().click();
    flushSync();
    expect(option('Context tokens').value).toBe('');
    expect(option('Input price').value).toBe('');
  }
  expect(option('Output tokens').value).toBe(String(record.maxOutputTokens));
});

it('matches the catalog by the unsaved endpoint', async () => {
  configure = (p) => (p.gateway.models = { [MODEL]: { structuredOutput: 'auto' } });
  await open();
  const shown = (name: string) =>
    !!document.querySelector(`${row(`providers.${name}.models`)} [data-testid="catalog-facts"]`);
  expect([shown('claude'), shown('gateway')]).toEqual([true, false]);
  typeIn(field('providers.claude.endpoint'), 'https://gateway.example');
  typeIn(field('providers.gateway.endpoint'), 'https://api.anthropic.com/');
  expect([shown('claude'), shown('gateway')]).toEqual([false, true]);
  typeIn(field('providers.claude.endpoint'), 'https://x.example');
  expect(shown('claude')).toBe(true);
});

it('disables only the locked option of a model for manual edits', async () => {
  locked = [`providers.claude.models.${MODEL}.contextTokens`];
  await open();
  const context = option('Context tokens');
  expect(context.disabled).toBe(true);
  expect(context.closest('.entry-field')?.querySelector('.lock')).toBeTruthy();
  for (const label of ['Output tokens', 'Structured output', 'Input price'])
    expect(option(label).disabled).toBe(false);
  typeIn(option('Output tokens'), '77');
  expect(option('Output tokens').value).toBe('77');
});

it('keeps an entry that holds a lock, and adds none under one', async () => {
  locked = [
    `providers.claude.models.${MODEL}.pricing`,
    'providers.claude.models.fixed',
    'providers.gateway.headers.X-Team',
  ];
  configure = (p) => {
    p.gateway.kind = 'openai';
    p.gateway.headers = { 'X-Team': 'a', 'X-Other': 'b' };
  };
  // the entry is not declared, so only the lock keeps it
  const answer = globalThis.fetch;
  vi.stubGlobal('fetch', async (url: string, init?: RequestInit) => {
    const res = await answer(url, init);
    if (!url.endsWith('/settings/models')) return res;
    return new Response(JSON.stringify({ ...(await res.json()), declared: {} }));
  });
  await open();
  expect(option('Input price').disabled).toBe(true);
  expect(option('Context tokens').disabled).toBe(false);
  expect(one<HTMLButtonElement>(`[aria-label="Remove the options of ${MODEL}"]`).disabled).toBe(
    true,
  );

  const models = one(row('providers.claude.models'));
  const add = models.querySelector<HTMLInputElement>('.add input')!;
  typeIn(add, 'fixed');
  key(add, 'Enter');
  expect(models.querySelector('[data-entry="fixed"]')).toBeNull();
  expect(models.textContent).toContain('fixed is locked');

  const headers = [
    ...document.querySelectorAll<HTMLInputElement>(`${row('providers.gateway.headers')} li input`),
  ];
  expect(headers.map((x) => x.disabled)).toEqual([true, true, false, false]);
  const rows = [...document.querySelectorAll(`${row('providers.gateway.headers')} li`)];
  expect(rows.map((x) => !!x.querySelector('.lock[title*="locked"]'))).toEqual([true, false]);
});

it('offers a role only the models that the unsaved allowed models permit', async () => {
  configure = (p) => {
    p.claude.allowedModels = [MODEL, 'claude-opus-4-5', 'my-own-model'];
    p.gateway.allowedModels = ['first', 'second'];
  };
  await open();
  const roleModel = (i: number) =>
    document.querySelectorAll<HTMLInputElement>(
      `${row('roles.draft')} .members > :nth-child(2) input`,
    )[i];
  const offered = () => {
    roleModel(0).dispatchEvent(new Event('focus'));
    flushSync();
    const ids = options().map((o) => o.querySelector('.mono')?.textContent);
    roleModel(0).dispatchEvent(new Event('blur'));
    flushSync();
    return ids;
  };
  const listed = () =>
    [...document.querySelectorAll<HTMLOptionElement>(`${row('roles.draft')} datalist option`)].map(
      (o) => o.value,
    );
  const press = (label: string, path: string) => {
    one<HTMLButtonElement>(`${row(path)} [aria-label="${label}"]`).click();
    flushSync();
  };
  expect(offered()).toEqual([MODEL, 'claude-opus-4-5', 'my-own-model']);
  // the provider's status names claude-opus-4-5 as well, which the list does not allow
  expect(listed()).toEqual(['first', 'second']);

  press('Remove my-own-model', 'providers.claude.allowedModels');
  press('Remove claude-opus-4-5', 'providers.claude.allowedModels');
  press('Remove first', 'providers.gateway.allowedModels');
  expect(offered()).toEqual([MODEL]);
  expect(listed()).toEqual(['second']);

  const add = one<HTMLInputElement>(`${row('providers.claude.allowedModels')} .add input`);
  typeIn(add, 'brand-new');
  key(add, 'Enter');
  expect(offered()).toEqual([MODEL, 'brand-new']);
});

it('suggests the models of unsaved role entries elsewhere', async () => {
  const roles = {
    draft: [
      { provider: 'claude', model: '' },
      { provider: 'gateway', model: '' },
    ],
    repair: [
      { provider: 'claude', model: '' },
      { provider: 'gateway', model: '' },
    ],
  };
  configure = (p) => (p.gateway.allowedModels = ['gateway-custom', 'other']);
  const answer = globalThis.fetch;
  vi.stubGlobal('fetch', async (url: string, init?: RequestInit) => {
    const res = await answer(url, init);
    if (!url.endsWith('/settings/models')) return res;
    const k = await res.json();
    return new Response(JSON.stringify({ ...k, effective: { ...k.effective, roles } }));
  });
  await open();
  const inputOf = (role: string, i: number) =>
    document.querySelectorAll<HTMLInputElement>(
      `${row(`roles.${role}`)} .members > :nth-child(2) input`,
    )[i];
  const offered = (el: HTMLInputElement) => {
    el.dispatchEvent(new Event('focus'));
    flushSync();
    const ids = options().map((o) => o.querySelector('.mono')?.textContent);
    el.dispatchEvent(new Event('blur'));
    flushSync();
    return ids;
  };
  const listed = (path: string) =>
    [...document.querySelectorAll<HTMLOptionElement>(`${row(path)} datalist option`)].map(
      (o) => o.value,
    );
  const addModel = () => one<HTMLInputElement>(`${row('providers.claude.models')} .add input`);
  expect(offered(inputOf('repair', 0))).not.toContain('claude-custom');

  typeIn(inputOf('draft', 0), 'claude-custom');
  typeIn(inputOf('draft', 1), 'gateway-blocked');
  expect(offered(inputOf('repair', 0))).toContain('claude-custom');
  expect(offered(addModel())).toContain('claude-custom');
  // the other provider's entry, and the allowed models of its own
  expect(listed('providers.gateway.models')).toContain('gateway-blocked');
  expect(listed('providers.gateway.models')).not.toContain('claude-custom');
  expect(listed('roles.repair')).toEqual(['gateway-custom', 'other']);
  // the list a model is typed in does not suggest it back
  typeIn(inputOf('draft', 0), 'claude-cust');
  expect(offered(inputOf('draft', 0))).not.toContain('claude-cust');

  // allowed models that are not saved yet decide as well
  const allow = one<HTMLInputElement>(`${row('providers.claude.allowedModels')} .add input`);
  typeIn(allow, MODEL);
  key(allow, 'Enter');
  expect(offered(inputOf('repair', 0))).toEqual([MODEL]);
});

it('is read-only from the start of a reload, which asks the server anew', async () => {
  await open();
  expect(policy.ages).toEqual([undefined]);
  const disabled = () => {
    flushSync();
    return [...form().querySelectorAll<HTMLInputElement>('input, select')].every((c) => c.disabled);
  };
  const reload = () => one<HTMLButtonElement>('[aria-label="Reload models"]').click();
  typeIn(field('providers.claude.contextTokens'), '5000');

  let late = () => {};
  policy.gate = new Promise((resolve) => (late = resolve));
  reload();
  expect(disabled()).toBe(true);
  expect(policy.ages).toEqual([undefined, 0]);
  // a second reload is refused, and the late answer of the first does not undo that
  policy.gate = Promise.resolve();
  policy.writable = false;
  reload();
  await vi.waitFor(() => {
    flushSync();
    expect(document.querySelector('[data-testid="models-read-only"]')).toBeTruthy();
  });
  late();
  await new Promise((resolve) => setTimeout(resolve));
  expect(disabled()).toBe(true);

  policy.writable = true;
  reload();
  await vi.waitFor(() => expect(disabled()).toBe(false));
  // the reload keeps what was typed
  expect(field('providers.claude.contextTokens').value).toBe('5000');
});

it('stays read-only until the policy is read, and when it cannot be', async () => {
  let answer = () => {};
  policy.gate = new Promise((resolve) => (answer = resolve));
  await open(false);
  const adds = () =>
    [...document.querySelectorAll('button')].find((b) => b.textContent?.includes('Add provider'));
  const readOnly = () => {
    flushSync();
    const controls = [...form().querySelectorAll<HTMLInputElement>('input, select')];
    return !!adds()?.disabled && fillButton().disabled && controls.every((c) => c.disabled);
  };
  expect(readOnly()).toBe(true);
  // nothing claims that the server refuses changes before it said so
  expect(document.querySelector('[data-testid="models-read-only"]')).toBeNull();
  answer();
  await vi.waitFor(() => expect(readOnly()).toBe(false));

  // a failed read, then a retry that succeeds
  if (app) await unmount(app);
  policy.gate = Promise.reject(new Error('unreachable'));
  policy.gate.catch(() => {});
  await open(false);
  await vi.waitFor(() => {
    flushSync();
    expect(one('[data-testid="models-read-only"]').textContent).toContain('Could not read');
  });
  expect(readOnly()).toBe(true);
  policy.gate = Promise.resolve();
  one<HTMLButtonElement>('[aria-label="Reload models"]').click();
  await vi.waitFor(() => expect(readOnly()).toBe(false));

  // an answer without the policy is not a permission
  if (app) await unmount(app);
  policy.writable = undefined;
  await open(false);
  await vi.waitFor(() => {
    flushSync();
    expect(document.querySelector('[data-testid="models-read-only"]')).toBeTruthy();
  });
  expect(readOnly()).toBe(true);
});
