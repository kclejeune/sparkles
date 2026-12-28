// Randomized action sequences over compacting a dataset from the Storage page, while the page
// changes the dataset, the caller changes and the server answers late (`auth-sim.ts`).

import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { mount, unmount } from 'svelte';
import { afterAll, beforeAll, beforeEach, expect, test, vi } from 'vitest';
import { setAuthHooks, type CompactionStatus } from './api';
import { app, toasts } from './app.svelte';
import { auth } from './auth.svelte';
import {
  buttons,
  may,
  reply,
  settle,
  signIn,
  simActions,
  simOptions,
  SimServer,
  simulate,
  type Grant,
  type Request,
  type SimAction,
} from './auth-sim';
import ServerPage from '../routes/admin/server/+page.svelte';
import StoragePage from '../routes/admin/storage/+page.svelte';

const DATASETS = ['wiki', 'notes'];
const AT = '2026-01-01T00:00:00Z';
const location = $state({ url: new URL('http://localhost/ui/admin/storage?ds=wiki') });
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({
  page: {
    params: {},
    get url() {
      return location.url;
    },
  },
}));
const shown = () => location.url.searchParams.get('ds')!;
const show = (ds: string) =>
  void (location.url = new URL(`http://localhost/ui/admin/storage?ds=${ds}`));

const status = (dataset: string): CompactionStatus =>
  ({
    dataset,
    enabled: true,
    serverEnabled: true,
    policy: {},
    own: {},
    state: 'idle',
    measures: { generation: 'g1', baseQuads: 1, deltaQuads: 1, threshold: 10 },
  }) as unknown as CompactionStatus;

class StorageServer extends SimServer {
  writes: string[] = [];
  polls = 0;
  /** Who confirmed the compaction of which dataset. */
  consent: string | null = null;

  constructor() {
    super(DATASETS);
  }

  protected answer({ method, path }: Request): Response {
    const segs = path.split('/');
    const { confirmed } = this;
    const by = confirmed?.name ?? 'nobody';
    if (path === '/api/v1/server') return reply({ readOnly: false, datasets: [] });
    if (path === '/api/v1/server/ready')
      return reply({
        status: 'ready',
        datasets: DATASETS.map((name) => ({ name, deltaQuads: 1e9, walBytes: 0 })),
      });
    if (segs[3] === 'datasets' && segs[5] === 'settings' && segs[6] === 'compaction')
      return reply(status(segs[4]));
    if (segs[3] === 'server' && segs[4] === 'tasks' && segs[5]) {
      const id = segs[5];
      this.polls++;
      if (!id.startsWith(`${by}-`)) this.faults.push(`${by} follows ${id}`);
      return reply(this.#task(id, 'running'));
    }
    const ds = segs[3] === 'datasets' ? segs[4] : '';
    if (method === 'GET') return reply({ error: 'not here' }, 404);
    this.writes.push(`${method} ${path}`);
    if (!may(confirmed, 'server-admin') || this.consent !== `${by} ${ds}`)
      this.faults.push(`${method} ${path} for ${by}, confirmed for ${this.consent}`);
    return reply(this.#task(`${by}-${ds}`, 'running'), 202);
  }

  #task(id: string, state: string) {
    return { id, kind: 'compact', dataset: id.split('-')[1], state, startedAt: AT, message: id };
  }
}

let server = new StorageServer();

beforeAll(async () => {
  vi.useFakeTimers({
    toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
    now: Date.parse(AT),
  });
  vi.stubGlobal('fetch', (path: string, init?: RequestInit) => server.fetch(path, init));
  const first = auth.ensure();
  await settle(server);
  server.answerRead();
  await first;
});
afterAll(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
beforeEach(() => {
  document.body.replaceChildren();
  app.datasets = DATASETS.map((name) => ({
    name,
    id: name,
    type: 'persistent',
  })) as typeof app.datasets;
});

const openDialog = () => [...document.querySelectorAll('dialog')].find((d) => d.open);

async function open(Page: typeof StoragePage | typeof ServerPage = StoragePage) {
  server = new StorageServer();
  toasts.items = [];
  show('wiki');
  await signIn(server);
  const timers = vi.getTimerCount();
  const component = mount(Page, { target: document.body });
  await settle(server);
  let mounted = true;
  const close = async () => {
    if (mounted) await unmount(component);
    mounted = false;
  };
  return {
    close,
    async end() {
      await close();
      const { requests } = server;
      server.releaseAll();
      await settle(server);
      vi.advanceTimersByTime(60_000);
      await settle(server);
      document.body.replaceChildren();
      return { requests: server.requests - requests, timers: vi.getTimerCount() - timers };
    },
  };
}

const ask = () => buttons('Compact…')[0]?.click();
function submit() {
  const button = openDialog()?.querySelector<HTMLButtonElement>('.actions .solid');
  if (!button || button.disabled) return;
  server.consent = `${server.confirmed?.name} ${shown()}`;
  button.click();
}

type Action = SimAction | { do: 'dataset' | 'ask' | 'submit' | 'close' | 'tick' };
const actions = gen.array(
  gen.frequency([
    ...simActions(['server-admin', 'server-admin', 'admin', 'read']),
    [2, gen.constant({ do: 'dataset' })],
    [6, gen.constant({ do: 'ask' })],
    [6, gen.constant({ do: 'submit' })],
    [1, gen.constant({ do: 'close' })],
    [2, gen.constant({ do: 'tick' })],
  ] as [number, ReturnType<typeof gen.constant<Action>>][]),
  { minLength: 1, maxLength: 30 },
);

async function step(action: Action) {
  switch (action.do) {
    case 'dataset':
      return show(shown() === 'wiki' ? 'notes' : 'wiki');
    case 'ask':
      return ask();
    case 'submit':
      return submit();
    case 'close':
      return buttons('Cancel', openDialog())[0]?.click();
    case 'tick':
      return void vi.advanceTimersByTime(1000);
    default:
      return simulate(server, action);
  }
}

propTest(
  'the storage page compacts only what the present administrator confirmed',
  { ...simOptions, maxRuns: 40 },
  property(actions, gen.bool(0.7), async (sequence, honorsAbort, cx) => {
    const page = await open();
    server.honorsAbort = honorsAbort;
    try {
      for (const action of sequence) {
        const told = toasts.items.length;
        const { length } = server.writes;
        await step(action);
        await settle(server);
        if (server.writes.length > length) cx.collect('written');
        expect(server.faults).toEqual([]);
        const now = server.confirmed;
        if (!now) continue;
        if (!may(now, 'server-admin')) expect(openDialog()).toBeUndefined();
        const other = now.name === 'alice' ? 'bob' : 'alice';
        expect(document.body.textContent).not.toContain(`${other}-`);
        for (const t of toasts.items.slice(told)) expect(t.detail ?? '').not.toContain(other);
      }
      const left = await page.end();
      expect(left.requests, 'requests after the page closed').toBe(0);
      expect(left.timers, 'timers after the page closed').toBeLessThanOrEqual(0);
    } finally {
      await page.end();
    }
  }).cover('written', 1),
);

const takeOver = async (grant: Grant, name: 'alice' | 'bob') => {
  server.caller = { name, grant };
  void auth.recheck();
  await settle(server);
  server.answerRead();
};
const ENDINGS: [string, (close: () => Promise<void>) => Promise<void>][] = [
  ['another caller', () => takeOver('server-admin', 'bob')],
  ['a new read of the caller', async () => void auth.recheck()],
  ['a lost grant', () => takeOver('admin', 'alice')],
  ['another dataset', async () => show('notes')],
  ['the page closing', (close) => close()],
];

test.each(ENDINGS)('%s stops a compaction before it is sent', async (_, end) => {
  const page = await open();
  ask();
  await settle(server);
  const token = Promise.withResolvers<void>();
  setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
  try {
    submit();
    await settle(server);
    await end(page.close);
    await settle(server);
    token.resolve();
    await settle(server);
    expect(server.writes).toEqual([]);
    expect(server.faults).toEqual([]);
  } finally {
    setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
    await page.end();
  }
});

test('another administrator neither confirms nor follows the compaction', async () => {
  const page = await open();
  ask();
  await settle(server);
  submit();
  submit();
  await settle(server);
  expect(server.writes).toEqual(['POST /api/v1/datasets/wiki/compact']);
  expect(server.polls).toBe(1);
  ask();
  await settle(server);
  await takeOver('server-admin', 'bob');
  await settle(server);
  expect(openDialog()).toBeUndefined();
  vi.advanceTimersByTime(5000);
  await settle(server);
  expect(server.polls).toBe(1);
  expect(server.faults).toEqual([]);
  await page.end();
});

const replace = () =>
  void (app.datasets = app.datasets.map((d) => ({ ...d, id: `${d.id}-2` })) as typeof app.datasets);

test('a compaction is not sent for a dataset that took the name', async () => {
  const page = await open();
  const token = Promise.withResolvers<void>();
  // confirmed before the page shows the change
  ask();
  await settle(server);
  replace();
  submit();
  await settle(server);
  expect(server.writes).toEqual([]);
  expect(openDialog()).toBeUndefined();
  ask();
  await settle(server);
  setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
  try {
    submit();
    await settle(server);
    replace();
    token.resolve();
    await settle(server);
    expect(server.writes).toEqual([]);
  } finally {
    setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
    await page.end();
  }
});

test('a compaction from the Server page is sent once, and not after the page closes', async () => {
  const page = await open(ServerPage);
  const compact = () =>
    [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Compact');
  expect(compact()).toBeDefined();
  server.consent = 'alice wiki';
  const token = Promise.withResolvers<void>();
  setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
  try {
    compact()?.click();
    await settle(server);
    await page.close();
    token.resolve();
    await settle(server);
    expect(server.writes).toEqual([]);
  } finally {
    setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
    await page.end();
  }
});

test('a compaction answered after its dataset was replaced is not followed', async () => {
  const page = await open();
  ask();
  await settle(server);
  server.holding = true;
  submit();
  await settle(server);
  expect(server.writes).toHaveLength(1);
  replace();
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(server.polls).toBe(0);
  expect(document.body.textContent).not.toContain('task alice-wiki');
  expect(toasts.items.map((t) => t.text)).toEqual(['Compaction of wiki started']);
  await page.end();
});

test.each([
  ['its dataset is replaced', async () => replace()],
  ['its caller loses every grant', () => takeOver('none', 'alice')],
])('a compaction is no longer followed once %s', async (_, end) => {
  const page = await open();
  ask();
  await settle(server);
  submit();
  await settle(server);
  expect(document.body.textContent).toContain('task alice-wiki');
  const { polls } = server;
  expect(polls).toBe(1);
  await end();
  await settle(server);
  vi.advanceTimersByTime(5000);
  await settle(server);
  expect(server.polls).toBe(polls);
  expect(document.body.textContent).not.toContain('task alice-wiki');
  await page.end();
});

test('a compaction answered after its caller lost every grant is not followed', async () => {
  const page = await open();
  ask();
  await settle(server);
  server.holding = true;
  submit();
  await settle(server);
  expect(server.writes).toHaveLength(1);
  server.holding = false;
  await takeOver('none', 'alice');
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(toasts.items.map((t) => t.text)).toEqual(['Compaction of wiki started']);
  vi.advanceTimersByTime(5000);
  await settle(server);
  expect(server.polls).toBe(0);
  expect(document.body.textContent).not.toContain('task alice-wiki');
  // nor does it appear when the grant returns
  await takeOver('server-admin', 'alice');
  await settle(server);
  expect(server.polls).toBe(0);
  await page.end();
});
