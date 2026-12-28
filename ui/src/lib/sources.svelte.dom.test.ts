// The shell's catalog poller and the real Sources pages share a caller. The server
// snapshots each answer at fetch, even when it delivers that answer after an abort.
import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import { afterAll, beforeAll, expect, test, vi } from 'vitest';
import { goto } from '$app/navigation';
import Layout from '../routes/sources/+layout.svelte';
import Index from '../routes/sources/+page.svelte';
import Detail from '../routes/sources/[id]/+page.svelte';
import Version from '../routes/sources/[id]/versions/[version]/+page.svelte';
import DatasetSources from './components/sources/DatasetSources.svelte';
import { app, toasts } from './app.svelte';
import { auth } from './auth.svelte';
import {
  button,
  choose,
  may,
  reply,
  settle,
  signIn,
  simActions,
  simOptions,
  SimServer,
  simulate,
  type,
  type Request,
  type SimAction,
} from './auth-sim';
import { PollRetry } from './poll';
import { taskFeed } from './tasks.svelte';
import { sourceCatalog } from './source-catalog.svelte';
import { forgetSourceTasks, watchSourceCatalog } from './source-tasks.svelte';
import { list, resource, readOnly, schedule, sourceTask, usage } from './sources-fixture';
import type { SourceRecipe, SourceTask } from './sources-api';

const view = $state({ id: 'obo-go', url: new URL('http://localhost/ui/sources/obo-go') });
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({
  page: {
    get url() {
      return view.url;
    },
    get params() {
      return { id: view.id, version: '2' };
    },
  },
}));

const datasets = ['wiki', 'notes'];
const ids = ['obo-go', 'obo-chebi'];
const graph = 'urn:example';
const running = sourceTask({ id: 'running', kind: 'source-fetch' });
const failed = sourceTask({ id: 'failed', kind: 'source-check', state: 'failed' });
class Server extends SimServer {
  writable = true;
  refused = 0;
  probes = 0;
  manifestReads = 0;
  mirror = false;
  branchDatasetId?: string;
  created = false;
  writes: Request[] = [];
  tasks: SourceTask[] = [running, failed];
  constructor() {
    super(datasets);
    this.honorsAbort = false;
  }
  protected answer(r: Request) {
    const { path, body, method } = r;
    const segs = path.split('/');
    const isResource = segs[3] === 'server' && segs[4] === 'catalog' && segs[5] === 'resources';
    const isDsCatalog = segs[3] === 'datasets' && segs[5] === 'catalog';
    const id = isResource ? segs[6] : segs[3] === 'datasets' ? segs[4] : segs[5];
    const by = this.confirmed?.name;
    const record = (key: string) => {
      const item = resource(key, { title: `${by}-private-${key}` });
      return this.writable ? item : readOnly(item);
    };
    if (method === 'GET') {
      if (path === '/api/v1/server/catalog/resources') {
        this.probes++;
        if (this.refused) return reply({ error: 'refused' }, this.refused);
        return reply(list(ids.map(record), this.writable ? ['*'] : []));
      }
      if (segs[3] === 'server' && segs[4] === 'tasks') return reply({ tasks: this.tasks });
      if (path === '/api/v1/datasets')
        return reply({
          datasets: this.created ? [...app.datasets, { name: 'fresh', id: 'fresh' }] : app.datasets,
        });
      if (segs[3] === 'datasets' && segs[5] === 'branches')
        return reply({
          datasetId: this.branchDatasetId ?? app.datasets.find((d) => d.name === id)?.id,
          branches: [{ name: 'main', id, head: 7 }],
        });
      if (segs[3] === 'datasets' && segs[5] === 'stats') return reply({ graphs: [] });
      if (isDsCatalog) {
        this.manifestReads++;
        return reply({
          by: `${by}-private-${id}`,
          plan: {
            files: [
              { source: { resource: ids[0], version: '2' }, graph, url: 'https://example.org' },
            ],
          },
        });
      }
      if (path.endsWith('/usage'))
        return reply(
          usage(record(id), this.mirror ? [{ dataset: 'wiki', graph, mirror: true }] : []),
        );
      if (path.endsWith('/schedule')) return reply(schedule(id));
      if (isResource) return reply(record(id), 200, { ETag: '"rev"' });
      return reply({});
    }
    this.writes.push(r);
    const mirror = path.endsWith('/mirror');
    if (
      !by ||
      !this.writable ||
      (mirror && !may(this.confirmed, 'admin')) ||
      (isDsCatalog && !may(this.confirmed, 'write')) ||
      (path === '/api/v1/datasets' && !may(this.confirmed, 'server-admin'))
    )
      this.faults.push(`${method} ${path} by ${by}`);
    if (isResource && id && id !== view.id) this.faults.push(`wrong source ${id}`);
    if (path === '/api/v1/server/catalog/sources/plan')
      return reply({
        files: (body as SourceRecipe).inputs.map((i) => ({ ...i, url: `${by}-private-url` })),
      });
    if (path === '/api/v1/server/catalog/resources')
      return reply(record((body as { id: string }).id));
    if (path === '/api/v1/datasets') {
      this.created = true;
      return reply({ name: 'fresh', id: 'fresh' });
    }
    if (method === 'PUT') return reply(record(id));
    if (isResource && method === 'DELETE') return reply(null, 204);
    return reply(
      sourceTask({
        id: String(this.writes.length),
        kind: mirror ? 'source-mirror' : 'source-load',
      }),
      202,
    );
  }
}

let server = new Server();
beforeAll(async () => {
  vi.useFakeTimers({
    toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
  });
  vi.stubGlobal('fetch', (path: string, init?: RequestInit) => server.fetch(path, init));
  const first = auth.ensure();
  await settle(server);
  server.answerRead();
  await first;
});
afterAll(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

type Page = 'index' | 'detail' | 'version' | 'dataset';
const dialog = () => document.querySelector<HTMLDialogElement>('dialog[open]');
const route = (ds: string, branch: string) =>
  new URL(`http://localhost/ui/datasets/${ds}?tab=sources&branch=${branch}`);
async function open(page: Page = 'detail') {
  server = new Server();
  vi.mocked(goto).mockClear();
  sourceCatalog.reset();
  forgetSourceTasks();
  toasts.items = [];
  app.datasets = datasets.map((name) => ({
    name,
    id: name,
    type: 'persistent',
  })) as typeof app.datasets;
  view.id = ids[0];
  view.url =
    page === 'dataset' ? route('wiki', 'main') : new URL('http://localhost/ui/sources/' + view.id);
  await signIn(server);
  const stop = $effect.root(() => {
    $effect(watchSourceCatalog);
  });
  const children = createRawSnippet(() => ({
    render: () => '<div></div>',
    setup(target) {
      const component =
        page === 'dataset'
          ? mount(DatasetSources, {
              target,
              props: {
                get ds() {
                  return view.url.pathname.split('/').at(-1)!;
                },
              },
            })
          : mount(page === 'index' ? Index : page === 'version' ? Version : Detail, { target });
      return () => void unmount(component);
    },
  }));
  const component = mount(Layout, { target: document.body, props: { children } });
  await settle(server);
  return async () => {
    await unmount(component);
    stop();
    sourceCatalog.reset();
    server.releaseAll();
    await settle(server);
    document.body.replaceChildren();
  };
}

const ops = [
  'register',
  'edit',
  'delete',
  'fetch',
  'check',
  'mirror',
  'plan',
  'load',
  'retry',
  'cancel',
  'version',
  'reload',
] as const;
type Op = (typeof ops)[number];
const pageOf = (op: Op): Page =>
  op === 'register'
    ? 'index'
    : op === 'version'
      ? 'version'
      : op === 'reload'
        ? 'dataset'
        : 'detail';
function submit(form: HTMLFormElement) {
  form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
}
async function prepare(op: Op, ds = 1) {
  if (op === 'check' || op === 'fetch' || op === 'version' || op === 'retry' || op === 'cancel') {
    const label = {
      check: 'Check now',
      fetch: 'Fetch',
      version: 'Fetch files',
      retry: 'Retry',
      cancel: 'Cancel',
    }[op];
    const b = button(label);
    return () => b.click();
  }
  if (op === 'reload') {
    type(document.querySelector('input[type=number]'), '7');
    flushSync();
    submit(document.querySelector('form')!);
    await settle(server);
  }
  const label = {
    register: 'Register source',
    edit: 'Edit',
    delete: 'Delete',
    mirror: 'Create mirror',
    plan: 'Load…',
    load: 'Load…',
    reload: 'Reload graphs…',
  }[op];
  button(label).click();
  await settle(server);
  if (op === 'reload' || op === 'delete') {
    const b = dialog()!.querySelector<HTMLButtonElement>('button.solid')!;
    return () => b.click();
  }
  const form = dialog()!.querySelector('form')!;
  if (op === 'register') {
    type(form.querySelector('input'), 'new-id');
    form.querySelector<HTMLInputElement>('input[type=checkbox]')!.click();
  }
  if (op === 'edit' || op === 'register')
    type(form.querySelector('input[maxlength="512"]'), 'changed');
  else {
    type(form.querySelector('input[placeholder$=graph]'), graph);
    choose([...form.querySelectorAll('select')].at(-1), ds);
  }
  flushSync();
  if (op === 'load') {
    submit(form);
    await settle(server);
    const b = button('Start load');
    return () => b.click();
  }
  return () => submit(form);
}

for (const op of ops) {
  test(`${op} sends once even with two clicks in one turn`, async () => {
    const close = await open(pageOf(op));
    try {
      const send = await prepare(op);
      server.writes = [];
      send();
      send();
      await settle(server);
      expect(server.writes.map((r) => r.path)).toHaveLength(1);
      expect(server.faults).toEqual([]);
    } finally {
      await close();
    }
  });
  test(`${op} stops when the caller check starts after the click but before fetch`, async () => {
    const close = await open(pageOf(op));
    try {
      const send = await prepare(op);
      server.writes = [];
      send();
      void auth.recheck();
      await settle(server);
      expect(server.writes).toEqual([]);
    } finally {
      await close();
    }
  });
}

test('a refused catalog waits longer between caller checks, then recovers', async () => {
  const close = await open();
  try {
    server.refused = 401;
    await sourceCatalog.refresh();
    await settle(server);
    const first = server.probes;
    server.answerRead();
    await settle(server);
    expect(server.probes).toBe(first + 1);
    for (const delay of [1000, 2000, 4000]) {
      const probes = server.probes;
      server.answerRead();
      await settle(server);
      expect(auth.reader).toBeNull();
      expect(sourceCatalog.visible).toBe(false);
      vi.advanceTimersByTime(delay - 1);
      await settle(server);
      expect(server.probes).toBe(probes);
      vi.advanceTimersByTime(1);
      await settle(server);
      expect(server.probes).toBe(probes + 1);
    }
    server.refused = 0;
    await signIn(server);
    expect(button('Edit')).toBeDefined();
  } finally {
    await close();
  }
});

test('403 hides the catalog and only the scheduled probe asks again', async () => {
  const close = await open();
  try {
    await prepare('edit');
    server.refused = 403;
    await sourceCatalog.refresh();
    await settle(server);
    const before = server.probes;
    expect(dialog()).toBeNull();
    expect(document.body.textContent).not.toContain('alice-private');
    vi.advanceTimersByTime(29999);
    await settle(server);
    expect(server.probes).toBe(before);
    vi.advanceTimersByTime(1);
    await settle(server);
    expect(server.probes).toBe(before + 1);
    expect(server.heldReads).toHaveLength(0);
    server.refused = 0;
    vi.advanceTimersByTime(60000);
    await settle(server);
    expect(button('Edit')).toBeDefined();
    expect(dialog()).toBeNull();
  } finally {
    await close();
  }
});

async function grant(writable: boolean) {
  server.writable = writable;
  const holding = server.holding;
  server.holding = false;
  await sourceCatalog.refresh();
  await settle(server);
  server.holding = holding;
}

test('a newer grant decision wins over a delayed catalog and edit read', async () => {
  const close = await open();
  try {
    server.holding = true;
    button('Edit').click();
    void sourceCatalog.refresh();
    await settle(server);
    expect(server.waiting.map((r) => r.path)).toContain('/api/v1/server/catalog/resources/obo-go');
    await grant(false);
    expect(dialog()).toBeNull();
    server.releaseAll();
    await settle(server);
    expect(button('Edit')).toBeUndefined();
    expect(dialog()).toBeNull();
    await grant(true);
    expect(button('Edit')).toBeDefined();
    expect(dialog()).toBeNull();
  } finally {
    await close();
  }
});

for (const op of ['register', 'delete', 'edit', 'plan'] as const) {
  test(`a delayed ${op} answer never closes or redirects the next caller's dialog`, async () => {
    const close = await open(pageOf(op));
    try {
      const send = await prepare(op);
      server.holding = true;
      send();
      await settle(server);
      expect(server.waiting.some((r) => r.method !== 'GET')).toBe(true);
      server.holding = false;
      server.caller = { name: 'bob', grant: 'server-admin' };
      await signIn(server);
      await prepare(op);
      const next = dialog();
      expect(next).not.toBeNull();
      server.releaseAll();
      await settle(server);
      expect(dialog()).toBe(next);
      expect(goto).not.toHaveBeenCalled();
      expect(document.body.textContent).not.toContain('alice-private');
    } finally {
      await close();
    }
  });
}

function replace() {
  app.datasets = app.datasets.map((d) => ({ ...d, id: d.id + '-replacement' }));
}
for (const op of ['mirror', 'load', 'reload'] as const) {
  test(`${op} cannot follow a dataset name to a replacement`, async () => {
    const close = await open(pageOf(op));
    try {
      const send = await prepare(op);
      server.writes = [];
      replace();
      send();
      await settle(server);
      expect(server.writes).toEqual([]);
    } finally {
      await close();
    }
  });
}

for (const branch of ['main', 'draft']) {
  test(`a reload does not survive switching to ${branch === 'main' ? 'another dataset' : 'another branch'}`, async () => {
    const close = await open('dataset');
    try {
      const send = await prepare('reload');
      send();
      view.url = route(branch === 'main' ? 'notes' : 'wiki', branch);
      await settle(server);
      expect(server.writes).toEqual([]);
    } finally {
      await close();
    }
  });
}

async function prepareCreation() {
  button('Load…').click();
  flushSync();
  const form = dialog()!.querySelector('form')!;
  type(form.querySelector('input[placeholder$=graph]'), graph);
  form.querySelector<HTMLInputElement>('input[type=checkbox]')!.click();
  flushSync();
  type(
    [...form.querySelectorAll('input')].find((i) => i.required && !i.placeholder),
    'fresh',
  );
  submit(form);
  await settle(server);
}

test.each(['same', 'other', 'revoked'])(
  'a create and load checks the caller after creation (%s)',
  async (who) => {
    const close = await open();
    try {
      await prepareCreation();
      server.holding = true;
      button('Create and load').click();
      button('Create and load').click();
      await settle(server);
      expect(server.writes.map((r) => r.path)).toEqual([
        '/api/v1/server/catalog/sources/plan',
        '/api/v1/datasets',
      ]);
      server.holding = false;
      if (who === 'other') {
        server.caller = { name: 'bob', grant: 'server-admin' };
        await signIn(server);
      } else if (who === 'revoked') await grant(false);
      server.releaseAll();
      await settle(server);
      if (who === 'same')
        expect(server.writes[2]?.path).toBe('/api/v1/datasets/fresh/catalog/load');
      else expect(server.writes).toHaveLength(2);
      expect(dialog()).toBeNull();
    } finally {
      await close();
    }
  },
);

test.each([200, 401])(
  'a late dataset list after creation leaves the next caller and editor alone (%i)',
  async (status) => {
    const close = await open();
    try {
      await prepareCreation();
      server.holding = true;
      button('Create and load').click();
      await settle(server);
      server.release(); // Alice created fresh. Hold the list that confirms its identity.
      await settle(server);
      expect(server.waiting).toMatchObject([{ method: 'GET', path: '/api/v1/datasets' }]);

      server.holding = false;
      server.caller = { name: 'bob', grant: 'server-admin' };
      await signIn(server);
      await prepare('edit');
      const editor = dialog();
      expect(editor).not.toBeNull();
      const listed = app.datasets;
      const request = app.datasetsRequest;
      expect(listed.map((d) => d.name)).toEqual(datasets);

      server.release(0, status === 401 ? 401 : undefined);
      await settle(server);
      expect(server.heldReads).toHaveLength(0);
      expect(dialog()).toBe(editor);
      expect(app.datasets).toBe(listed);
      expect(app.datasetsRequest).toBe(request);
      expect(app.datasetsError).toBeNull();
      expect(server.writes.map((r) => r.path)).toEqual([
        '/api/v1/server/catalog/sources/plan',
        '/api/v1/datasets',
      ]);
    } finally {
      await close();
    }
  },
);

test('a current dataset list refusal still defers polling until the caller check finishes', async () => {
  const close = await open();
  try {
    const retry = new PollRetry();
    server.holding = true;
    const refresh = app.refreshDatasets(retry);
    await settle(server);
    expect(server.waiting).toMatchObject([{ method: 'GET', path: '/api/v1/datasets' }]);
    server.holding = false;
    server.release(0, 401);
    await refresh;
    await settle(server);
    expect(server.heldReads).toHaveLength(1);
    expect(retry.deferred).toBe(true);
    server.answerRead();
    await settle(server);
    expect(retry.deferred).toBe(false);
  } finally {
    await close();
  }
});

test('a failed caller check hides the catalog until Retry succeeds', async () => {
  const close = await open();
  try {
    await prepare('edit');
    void auth.recheck();
    await settle(server);
    server.answerRead(0, false);
    await settle(server);
    expect(dialog()).toBeNull();
    expect(document.body.textContent).not.toContain('alice-private');
    button('Retry').click();
    await settle(server);
    server.answerRead();
    await settle(server);
    expect(button('Edit')).toBeDefined();
    expect(dialog()).toBeNull();
  } finally {
    await close();
  }
});

for (const op of ['load', 'mirror'] as const) {
  test(`a ${op} retry keeps its destination after the dialog closes`, async () => {
    const close = await open();
    try {
      const send = await prepare(op, 2);
      send();
      await settle(server);
      expect(dialog()).toBeNull();
      const started = server.writes.at(-1);
      server.tasks = [
        sourceTask({
          id: String(server.writes.length),
          state: 'failed',
          kind: op === 'load' ? 'source-load' : 'source-mirror',
        }),
      ];
      await taskFeed.refresh();
      await settle(server);
      const retry = button('Retry');
      const count = server.writes.length;
      retry.click();
      retry.click();
      await settle(server);
      expect(server.writes.slice(count)).toEqual([started]);
      replace();
      button('Retry').click();
      await settle(server);
      expect(server.writes).toHaveLength(count + 1);
      await grant(false);
      expect(button('Retry')).toBeUndefined();
    } finally {
      await close();
    }
  });
}

type Action =
  | SimAction
  | {
      do:
        | 'send'
        | 'race'
        | 'navigate'
        | 'replace'
        | 'allow'
        | 'deny'
        | 'refresh'
        | 'tick'
        | 'again';
    };
const sequences = gen.array(
  gen.frequency([
    ...simActions(['server-admin', 'admin', 'write', 'read', 'none']),
    [6, gen.constant({ do: 'send' })],
    [3, gen.constant({ do: 'race' })],
    [4, gen.constant({ do: 'again' })],
    [4, gen.constantFrom({ do: 'allow' }, { do: 'deny' })],
    [4, gen.constantFrom({ do: 'navigate' }, { do: 'replace' }, { do: 'refresh' }, { do: 'tick' })],
  ] as [number, ReturnType<typeof gen.constant<Action>>][]),
  { minLength: 5, maxLength: 20 },
);

const actionPath = (op: Op, ds: string) => {
  const record = '/api/v1/server/catalog/resources/' + view.id;
  return {
    register: '/api/v1/server/catalog/resources',
    edit: record,
    delete: record,
    fetch: record + '/versions/2/fetch',
    version: record + '/versions/2/fetch',
    check: record + '/check',
    mirror: record + '/versions/2/mirror',
    plan: '/api/v1/server/catalog/sources/plan',
    load: '/api/v1/datasets/' + ds + '/catalog/load',
    retry: '/api/v1/server/catalog/resources/obo-go/check',
    cancel: '/api/v1/server/tasks/running/cancel',
    reload: '/api/v1/datasets/wiki/catalog/manifests/7/reload',
  }[op];
};

propTest(
  'only the chosen source action leaves its page, under the grants that still hold',
  { ...simOptions, maxRuns: 100 },
  property(gen.constantFrom(...ops), gen.int(1, 2), sequences, async (op, nth, actions, cx) => {
    const page = pageOf(op);
    const close = await open(page);
    try {
      // Keep the original control, including across navigation and a return
      // to the same account. Only a fresh user action can acquire a new one.
      const prepareAction = async () => {
        const send = await prepare(op, nth);
        return {
          send,
          by: server.confirmed,
          path: actionPath(op, datasets[nth - 1]),
          route: view.url.href,
          target: app.datasets[nth - 1].id,
        };
      };
      let chosen = await prepareAction();
      for (const step of actions) {
        const before = server.writes.length;
        let attempted = false;
        switch (step.do) {
          case 'race':
          case 'send':
            attempted = true;
            chosen.send();
            chosen.send();
            if (step.do === 'race') void auth.recheck();
            break;
          case 'again':
            if (
              !server.holding &&
              !dialog() &&
              server.writable &&
              sourceCatalog.visible &&
              may(server.confirmed, 'admin') &&
              view.id === ids[0] &&
              page !== 'dataset'
            ) {
              chosen = await prepareAction();
            }
            break;
          case 'allow':
          case 'deny':
            await grant(step.do === 'allow');
            break;
          case 'refresh':
            void sourceCatalog.refresh();
            break;
          case 'replace':
            replace();
            break;
          case 'navigate':
            if (page === 'dataset') view.url = route('notes', 'draft');
            else if (page !== 'index') {
              view.id = view.id === ids[0] ? ids[1] : ids[0];
              view.url = new URL('http://localhost/ui/sources/' + view.id);
            }
            break;
          case 'tick':
            vi.advanceTimersByTime(30000);
            break;
          default:
            await simulate(server, step);
        }
        await settle(server);
        const writes = server.writes.slice(before);
        if (attempted) {
          expect(writes.length).toBeLessThanOrEqual(1);
          if (writes.length) {
            cx.collect('sent');
            expect(step.do).toBe('send');
            expect(server.confirmed).toBe(chosen.by);
            expect(view.url.href).toBe(chosen.route);
            expect(writes[0].path).toBe(chosen.path);
            if (op === 'load' || op === 'mirror')
              expect(app.datasets[nth - 1].id).toBe(chosen.target);
            if (op === 'mirror')
              expect(writes[0].body).toEqual({ dataset: datasets[nth - 1], graph });
          } else cx.collect('stopped');
        } else if (step.do !== 'again') expect(writes).toEqual([]);
        expect(server.faults).toEqual([]);
        if (!server.confirmed) expect(sourceCatalog.visible).toBe(false);
        for (const name of ['alice', 'bob'])
          if (name !== server.confirmed?.name)
            expect(document.body.textContent).not.toContain(name + '-private');
        if (!server.writable) {
          expect(button('Edit')).toBeUndefined();
          expect(button('Register source')).toBeUndefined();
        }
      }
    } finally {
      await close();
    }
  })
    .cover('sent', 5)
    .cover('stopped', 10),
);

test.each(['probe', 'save', 'branch', 'stats', 'create', 'cancel'])(
  'a late 401 after a caller switch leaves the new editor open (%s)',
  async (kind) => {
    const close = await open();
    try {
      if (kind === 'create') await prepareCreation();
      const send =
        kind === 'probe'
          ? () => void sourceCatalog.refresh()
          : kind === 'create'
            ? () => button('Create and load').click()
            : await prepare(kind === 'save' ? 'edit' : kind === 'cancel' ? 'cancel' : 'plan');
      server.holding = true;
      send();
      await settle(server);
      if (kind === 'branch' || kind === 'stats') {
        server.release(); // load plan
        await settle(server);
        if (kind === 'stats') {
          server.release(); // branch list
          await settle(server);
        }
        expect(server.waiting[0].path).toBe(
          kind === 'stats' ? '/api/v1/datasets/wiki/stats' : '/api/v1/datasets/wiki/branches',
        );
      }
      expect(server.waiting).toHaveLength(1);
      server.holding = false;
      server.caller = { name: 'bob', grant: 'server-admin' };
      await signIn(server);
      await prepare('edit');
      const editor = dialog();
      expect(editor).not.toBeNull();
      server.release(0, 401);
      await settle(server);
      expect(server.heldReads).toHaveLength(0);
      expect(dialog()).toBe(editor);
      expect(document.body.textContent).toContain('bob-private');
    } finally {
      await close();
    }
  },
);

test('a mirror read for the previous dataset cannot promote to its replacement', async () => {
  const close = await open();
  try {
    server.mirror = true;
    sourceCatalog.readUsage([view.id], true);
    await settle(server);
    const promote = button('Promote…');
    expect(promote).toBeDefined();
    // The previous button is still on screen when the dataset list changes.
    server.holding = true;
    server.mirror = false;
    replace();
    promote.click();
    await settle(server);
    const form = dialog()?.querySelector('form');
    if (form) submit(form);
    await settle(server);
    expect(server.writes).toEqual([]);
    expect(button('Promote…')).toBeUndefined();
    server.releaseAll();
    await settle(server);
    expect(button('Promote…')).toBeUndefined();
  } finally {
    await close();
  }
});

test('a mirror read that spans a replacement needs fresh usage before promotion', async () => {
  const close = await open();
  try {
    server.mirror = true;
    server.holding = true;
    sourceCatalog.readUsage([view.id], true);
    await settle(server);
    expect(server.waiting.map((r) => r.path)).toEqual([
      '/api/v1/server/catalog/resources/obo-go/usage',
    ]);
    replace();
    server.release();
    await settle(server);
    expect(button('Promote…')).toBeUndefined();
    expect(server.waiting.map((r) => r.path)).toEqual([
      '/api/v1/server/catalog/resources/obo-go/usage',
    ]);
    server.releaseAll();
    await settle(server);
    button('Promote…').click();
    flushSync();
    submit(dialog()!.querySelector('form')!);
    await settle(server);
    expect(server.writes.map((r) => r.body)).toEqual([{ dataset: 'wiki', graph }]);
  } finally {
    await close();
  }
});

test('a load rejects branch metadata for another dataset with the selected name', async () => {
  const close = await open();
  try {
    const preview = await prepare('plan');
    server.branchDatasetId = 'other-wiki';
    preview();
    await settle(server);
    expect(button('Start load')).toBeUndefined();
    expect(dialog()?.querySelector('[role=alert]')?.textContent).toMatch(/dataset/i);
    expect(server.writes.map((r) => r.path)).toEqual(['/api/v1/server/catalog/sources/plan']);
    app.datasets = app.datasets.map((d) => (d.name === 'wiki' ? { ...d, id: 'other-wiki' } : d));
    await settle(server);
    expect(button('Start load')).toBeUndefined();
    choose([...dialog()!.querySelectorAll('select')].at(-1), 1);
    preview();
    await settle(server);
    expect(button('Start load')).toBeDefined();
  } finally {
    await close();
  }
});

test('a manifest read before discovery waits for a new read before offering reload', async () => {
  const close = await open('dataset');
  try {
    const listed = app.datasets;
    app.datasets = [];
    type(document.querySelector('input[type=number]'), '7');
    flushSync();
    submit(document.querySelector('form')!);
    await settle(server);
    expect(server.manifestReads).toBe(1);
    expect(button('Reload graphs…')).toBeUndefined();
    server.holding = true;
    app.datasets = listed;
    await settle(server);
    expect(server.manifestReads).toBe(2);
    expect(button('Reload graphs…')).toBeUndefined();
    server.releaseAll();
    await settle(server);
    button('Reload graphs…').click();
    flushSync();
    button('Reload graphs').click();
    await settle(server);
    expect(server.writes.map((r) => r.path)).toEqual([
      '/api/v1/datasets/wiki/catalog/manifests/7/reload',
    ]);
  } finally {
    await close();
  }
});

test.each(['reload', 'load'] as const)(
  'a %s retry checks its own graph access requirements',
  async (op) => {
    const close = await open(pageOf(op));
    try {
      const send = await prepare(op);
      send();
      await settle(server);
      const count = server.writes.length;
      const started = server.writes.at(-1);
      // Keep the session token and the recipe, but reduce the grant in whoami.
      auth.who = {
        ...auth.who!,
        server: [],
        datasets: { wiki: 'write' },
        restricted: { wiki: { graphs: true } },
      };
      server.tasks = [sourceTask({ id: String(count), dataset: 'wiki', state: 'failed' })];
      await settle(server);
      await taskFeed.refresh();
      await settle(server);
      button('Retry').click();
      await settle(server);
      expect(server.writes.slice(count)).toEqual(op === 'reload' ? [] : [started]);
      if (op === 'reload') {
        auth.who = { ...auth.who!, restricted: {} };
        await settle(server);
        await taskFeed.refresh();
        await settle(server);
        button('Retry').click();
        await settle(server);
        expect(server.writes.slice(count)).toEqual([started]);
      }
    } finally {
      await close();
    }
  },
);
