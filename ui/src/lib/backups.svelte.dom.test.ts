// Randomized action sequences over the Backups page and the Backups panel of a dataset,
// with their dialogs. The caller changes, loses the grant or is read again at any moment,
// and the server answers late, out of order or not at all (`auth-sim.ts`).
//
// The server names everything it returns after the caller it answered, so what one caller
// read is recognizable on the screen and in the requests of the next one.

import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { mount, unmount } from 'svelte';
import { afterAll, beforeAll, beforeEach, expect, test, vi } from 'vitest';
import { setAuthHooks, type Task } from './api';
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
  type,
  type Grant,
  type Request,
  type SimAction,
} from './auth-sim';
import {
  followTask,
  type BackupSummary,
  type Policy,
  type PolicyRun,
  type Repository,
} from './backups';
import BackupsPanel from './components/BackupsPanel.svelte';
import SourceTaskCard from './components/sources/SourceTaskCard.svelte';
import TaskList from './components/TaskList.svelte';
import TaskProgress from './components/TaskProgress.svelte';
import { sourceTask } from './sources-fixture';
import { taskFeed } from './tasks.svelte';
import BackupsPage from '../routes/admin/backups/+page.svelte';

const location = $state({ url: new URL('http://localhost/ui/admin/backups') });
vi.mock('$app/navigation', () => ({
  goto: vi.fn(async (to: string) => void (location.url = new URL(to, 'http://localhost'))),
}));
vi.mock('$app/state', () => ({
  page: {
    params: {},
    get url() {
      return location.url;
    },
  },
}));

const DS = 'wiki';
const AT = '2026-01-01T00:00:00Z';

const backup = (name: string, repository: string): BackupSummary => ({
  name,
  repository,
  dataset: { name: DS, id: 'id-wiki', type: 'persistent' },
  commit: { seq: 3, timestamp: AT, quads: 5, ref: 'c3' },
  created: AT,
  completed: AT,
  millis: 1,
  logicalBytes: 10,
  addedBytes: 10,
  policy: null,
  run: null,
  note: null,
});
const policy = (name: string, repository: string): Policy => ({
  name,
  repository,
  datasets: ['*'],
  schedule: '30 2 * * *',
  timezone: 'UTC',
  nameTemplate: '{dataset}-{time}',
  retention: { expireAfter: null, minCount: 1, maxCount: 2 },
  skipUnchanged: false,
  gcAfterRetention: false,
  catchUp: 'one',
  enabled: true,
  source: 'api',
  state: {
    nextRun: null,
    lastScheduledFor: null,
    lastRun: null,
    lastSuccess: null,
    consecutiveFailures: 0,
    runningTask: null,
  },
});
const policyRun = (name: string): PolicyRun => ({
  id: `run-${name}`,
  policy: name,
  trigger: 'manual',
  scheduledFor: null,
  started: AT,
  finished: AT,
  result: 'ok',
  datasets: [],
  retention: null,
  gc: null,
});

class BackupServer extends SimServer {
  /** Whoever gave the confirmation that a destructive request needs. */
  consent: string | null = null;
  writes: string[] = [];
  task = 0;
  /** What a poll of a task answers. */
  taskState = 'done';
  /** What the task list says of its one task. */
  listState = 'done';
  /** The path that answers 401, although the caller stays signed in. */
  refuses: string | null = null;
  log: string[] = [];

  constructor() {
    super([DS]);
  }

  /** What the request needs, as docs/API.md has it, or null when anyone may ask. */
  #needs({ method, path }: Request): Grant | null {
    if (path === '/api/v1/server/backups/repositories' && method === 'GET') return null;
    if (/^\/api\/v1\/(?:server(?:\/tasks)?|datasets|datasets\/\w+\/settings\/prefixes)$/.test(path))
      return null;
    if (path.startsWith('/api/v1/server/tasks/')) return 'read';
    if (/^\/api\/v1\/datasets\/[^/]+\/backups(?:\/|$)/.test(path))
      return method === 'GET' ? 'read' : 'admin';
    return 'server-admin';
  }

  protected answer(r: Request): Response {
    const { method, path } = r;
    const { confirmed } = this;
    const need = this.#needs(r);
    const line = `${method} ${path}`;
    const by = confirmed?.name ?? 'nobody';
    this.log.push(line);
    if (path === this.refuses) return reply({ error: 'sign in' }, 401);
    if (need && !may(confirmed, need)) this.faults.push(`${line} for ${by}`);
    const other = path.match(/-(alice|bob)\b/)?.[1];
    if (other && other !== by) this.faults.push(`${line} of ${other} for ${by}`);
    const body = r.body as { replace?: boolean } | null;
    if (method !== 'GET' && !path.endsWith('/preview') && !r.url.searchParams.has('dryRun')) {
      this.writes.push(line);
      if ((method === 'DELETE' && !path.startsWith('/api/v1/server/tasks/')) || body?.replace)
        if (this.consent !== by) this.faults.push(`${line} without consent of ${by}`);
    }

    const repo = `vault-${by}`;
    if (path === '/api/v1/server') return reply({ readOnly: false });
    if (path === '/api/v1/server/tasks')
      return reply({
        tasks: may(confirmed, 'read') ? [this.#task(`listed-${by}`, this.listState)] : [],
      });
    if (path === '/api/v1/datasets') return reply({ datasets: app.datasets });
    if (path.endsWith('/settings/prefixes')) return reply({ prefixes: {} });
    if (path === '/api/v1/server/backups/repositories') {
      if (may(confirmed, 'server-admin')) {
        const full: Repository = {
          name: repo,
          type: 'fs',
          path: '/srv/backups',
          source: 'api',
          id: 'id',
          status: { reachable: true, checked: AT, singleWriter: false },
          stats: null,
        };
        return reply({ repositories: [full] });
      }
      const brief = { name: repo, type: 'fs', readonly: false, reachable: true };
      return reply({ repositories: may(confirmed, 'admin') ? [brief] : [] });
    }
    if (path.startsWith('/api/v1/server/backups/repositories/') && path.endsWith('/backups')) {
      const older = r.url.searchParams.has('before');
      return reply({
        backups: [backup(older ? `old-${by}` : `new-${by}`, repo)],
        next: older ? null : `cursor-${by}`,
      });
    }
    if (path.startsWith('/api/v1/server/tasks/') && !may(confirmed, 'read'))
      return reply({ error: 'refused' }, 403);
    if (path.startsWith('/api/v1/server/tasks/'))
      return method === 'POST' && path.endsWith('/cancel')
        ? reply(null, 202)
        : reply(this.#task(path.split('/')[5], this.taskState));
    if (path === `/api/v1/datasets/${DS}/backups` && method === 'GET')
      return reply({ dataset: DS, datasetId: 'id-wiki', backups: [backup(`new-${by}`, repo)] });
    if (/^\/api\/v1\/datasets\/[^/]+\/backups\/[^/]+\/[^/]+$/.test(path) && method === 'GET')
      return reply({
        ...backup(path.split('/')[7], repo),
        generation: `generation-${by}`,
        indexFormat: 1,
        parent: null,
        server: { version: '1' },
        files: [],
        derived: { text: null },
      });
    if (path === '/api/v1/server/backups/policies' && method === 'GET')
      return reply({ policies: [policy(`nightly-${by}`, repo)] });
    if (path.endsWith('/preview')) return reply({ next: [AT], description: 'daily' });
    if (path.endsWith('/runs')) return reply({ runs: [policyRun(`nightly-${by}`)] });
    if (path.endsWith('/retention'))
      return reply({ dryRun: false, delete: [backup(`old-${by}`, repo)], keep: [] });
    if (path.endsWith('/locks')) {
      const lock = { id: `lock-${by}`, kind: 'shared', operation: 'gc', created: AT, stale: true };
      const holder = { host: 'h', pid: 1, server: 's', version: '1' };
      return reply({ locks: [{ ...lock, lastModified: AT, holder }] });
    }
    if (path.endsWith('/test')) return reply({ ok: true, conditionalWrites: true, steps: [] });
    if (method === 'DELETE') return reply(null, 204);
    if (method === 'PUT') return reply(policy(`nightly-${by}`, repo));
    if (method === 'POST') return reply(this.#task(`${++this.task}-${by}`, 'running'));
    this.faults.push(`${line} is unknown`);
    return reply(null, 404);
  }

  #task(id: string, state: string) {
    return {
      id,
      kind: 'backup-restore',
      dataset: DS,
      state,
      startedAt: AT,
      target: DS,
      message: id,
      cancellable: true,
    };
  }
}

let server = new BackupServer();

beforeAll(async () => {
  // task polls and the preview of a schedule run as the sequence moves the clock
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
  app.datasets = [
    { name: DS, id: 'id-wiki', type: 'persistent', head: 9, quads: 5 },
  ] as typeof app.datasets;
});

const openDialog = () => [...document.querySelectorAll('dialog')].filter((d) => d.open).at(-1);

type Action =
  | SimAction
  | { do: 'tab'; tab: string }
  /** Press a button, and with `through` also confirm and submit the dialog it opens. */
  | { do: 'press'; text: string; nth: number; through: boolean }
  | { do: 'confirm' | 'submit' | 'close' | 'tick' };

/** What a page offers: buttons by their text, or by their label when they show an icon. */
const PRESSED = {
  page: [
    ['Restore', 4],
    ['Verify', 2],
    ['Delete', 4],
    ['new-', 2],
    ['nightly-', 1],
    ['Run now', 2],
    ['Retention', 2],
    ['Remove', 1],
    ['Test connection', 1],
    ['Run GC', 1],
    ['Locks', 1],
    ['Apply now', 2],
    ['Edit', 2],
    ['Reload', 2],
    ['Refresh', 1],
  ],
  panel: [
    ['Restore…', 4],
    ['Verify…', 2],
    ['Delete', 3],
    ['new-', 3],
    ['Back up now', 4],
    ['Reload', 2],
  ],
} as const;

const tab = gen.constantFrom('backups', 'policies', 'activity', 'repositories');
const actions = (kind: keyof typeof PRESSED) =>
  gen.array(
    gen.frequency([
      ...simActions(['server-admin', 'server-admin', 'admin', 'read', 'none']),
      ...(kind === 'page'
        ? ([
            [
              2,
              gen.record({
                do: gen.constant('tab'),
                tab,
              }),
            ],
          ] as const)
        : []),
      [
        10,
        gen.record({
          do: gen.constant('press'),
          text: gen.frequency(PRESSED[kind].map(([text, n]) => [n, gen.constant(text)])),
          nth: gen.int(0, 1),
          through: gen.bool(0.4),
        }),
      ],
      [5, gen.record({ do: gen.constant('confirm') })],
      [6, gen.record({ do: gen.constant('submit') })],
      [1, gen.record({ do: gen.constant('close') })],
      [2, gen.record({ do: gen.constant('tick') })],
    ] as [number, ReturnType<typeof gen.constant<Action>>][]),
    { minLength: 1, maxLength: 40 },
  );

/** Give the confirmation the open dialog asks for. */
function confirm() {
  const dialog = openDialog();
  if (!dialog) return;
  const replace = dialog.querySelector<HTMLInputElement>('input[value=replace]');
  if (replace && !replace.checked) replace.click();
  return settle(server).then(() => {
    const field = [...dialog.querySelectorAll<HTMLInputElement>('label input.mono')].find((i) =>
      i.closest('label')?.textContent?.includes('to confirm'),
    );
    if (!field || field.disabled) return;
    type(field, field.placeholder);
    server.consent = server.confirmed?.name ?? null;
  });
}

/** A dialog that only asks takes the press on its button as the consent. */
function press(target: HTMLButtonElement | undefined) {
  const dialog = target?.closest('dialog');
  if (dialog && !dialog.querySelector('input.mono') && target?.matches('.danger.solid'))
    server.consent = server.confirmed?.name ?? null;
  target?.click();
}

function submit() {
  const dialog = openDialog();
  if (!dialog) return;
  press(
    [...dialog.querySelectorAll<HTMLButtonElement>('.actions .primary, .actions .solid')].at(-1),
  );
}

/** Everything on the screen that a server answer named after its caller. */
const shownNames = () => [
  ...new Set(
    [...(document.body.textContent ?? '').matchAll(/-(alice|bob|nobody)\b/g)].map((m) => m[1]),
  ),
];

type Kind = keyof typeof PRESSED;
/** Open the page on a tab, or the panel, for Alice, who administers the server. */
async function open(kind: Kind, from = 'backups') {
  server = new BackupServer();
  toasts.items = [];
  location.url = new URL(`http://localhost/ui/admin/backups?tab=${from}`);
  await signIn(server);
  const timers = vi.getTimerCount();
  const component =
    kind === 'page'
      ? mount(BackupsPage, { target: document.body })
      : mount(BackupsPanel, { target: document.body, props: { name: DS, info: app.datasets[0] } });
  await settle(server);
  let mounted = true;
  const close = async () => {
    if (mounted) await unmount(component);
    mounted = false;
  };
  return {
    close,
    /** Close it, and let every answer and timer that is left arrive. */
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

async function run(
  kind: Kind,
  from: string,
  sequence: Action[],
  honorsAbort: boolean,
  collect: (tag: string) => void = () => {},
) {
  const view = await open(kind, from);
  server.honorsAbort = honorsAbort;
  try {
    for (const action of sequence) {
      const told = toasts.items.length;
      const writes = server.writes.length;
      switch (action.do) {
        case 'tab':
          location.url = new URL(`http://localhost/ui/admin/backups?tab=${action.tab}`);
          break;
        case 'press': {
          const root = openDialog() ?? document;
          const found = [...root.querySelectorAll('button')].filter(
            (b) =>
              b.textContent?.trim().startsWith(action.text) ||
              b.getAttribute('aria-label')?.startsWith(action.text),
          );
          const pressed = found[action.nth % found.length || 0];
          press(pressed);
          if (!pressed || !action.through) break;
          await settle(server);
          await confirm();
          await settle(server);
          submit();
          break;
        }
        case 'confirm':
          await confirm();
          break;
        case 'submit':
          submit();
          break;
        case 'close':
          openDialog()?.querySelector<HTMLButtonElement>('[aria-label=Close]')?.click();
          break;
        case 'tick':
          vi.advanceTimersByTime(1000);
          break;
        default:
          await simulate(server, action);
      }
      await settle(server);
      if (server.writes.length > writes) collect('written');
      const now = server.confirmed;
      // the consent ends with the caller, the grant and every new read of the caller
      if (!now || now.name !== server.consent) server.consent = null;
      expect(server.faults, 'a request').toEqual([]);
      if (now) {
        expect(
          shownNames().filter((n) => n !== now.name),
          `what ${now.name} is shown`,
        ).toEqual([]);
        for (const t of toasts.items.slice(told))
          expect(`${t.text} ${t.detail ?? ''}`).not.toMatch(
            now.name === 'alice' ? /-bob\b/ : /-alice\b/,
          );
        if (!may(now, 'admin')) expect(openDialog()?.textContent ?? '').not.toContain('to confirm');
      }
    }
    const left = await view.end();
    expect(left.requests, 'requests after the page closed').toBe(0);
    expect(left.timers, 'timers after the page closed').toBeLessThanOrEqual(0);
  } finally {
    await view.end();
  }
}

for (const kind of ['page', 'panel'] as const)
  propTest(
    `the backups ${kind} asks and shows only what the present caller may have`,
    { ...simOptions, maxRuns: 60 },
    property(tab, actions(kind), gen.bool(0.7), (from, sequence, honorsAbort, cx) =>
      run(kind, from, sequence, honorsAbort, (tag) => cx.collect(tag)),
    ).cover('written', 1),
  );

const takeOver = async (grant: Grant, name: 'alice' | 'bob' = 'bob') => {
  server.caller = { name, grant };
  void auth.recheck();
  await settle(server);
  server.answerRead();
};
/** What takes an action away from Alice. */
const ENDINGS = {
  'another caller': () => takeOver('server-admin'),
  'a new read of the caller': async () => void auth.recheck(),
  'a lost grant': () => takeOver('read', 'alice'),
  'the view closing': (close: () => Promise<void>) => close(),
};
/** The dialogs that write, up to the press that sends the request. */
const DIALOGS = [
  ['deletion', 'page', 'Delete'],
  ['replacement', 'page', 'Restore'],
  ['verification', 'page', 'Verify'],
  ['backup', 'panel', 'Back up now'],
  ['policy deletion', 'policies', 'Delete'],
  ['policy change', 'policies', 'Edit'],
  ['repository removal', 'repositories', 'Remove'],
  ['repository change', 'repositories', 'Edit'],
  ['garbage collection', 'repositories', 'Run GC'],
] as const;
const named = (text: string) =>
  [...document.querySelectorAll('button')].find((b) =>
    (b.getAttribute('aria-label') ?? b.textContent?.trim())?.startsWith(text),
  );
async function prepare(from: (typeof DIALOGS)[number][1], text: string) {
  const view = await open(from === 'panel' ? 'panel' : 'page', from);
  named(text)?.click();
  await settle(server);
  expect(openDialog()).toBeDefined();
  await confirm();
  // the policy editor asks for its schedule a moment after it opens
  vi.advanceTimersByTime(1000);
  await settle(server);
  return view;
}
/** Send while the CSRF token is awaited, do `change`, and let the token arrive. */
async function whileWaiting(send: () => void, change: () => unknown) {
  const token = Promise.withResolvers<void>();
  setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
  try {
    send();
    await settle(server);
    expect(server.writes).toEqual([]);
    await change();
    token.resolve();
    await settle(server);
  } finally {
    setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
  }
}

for (const [ending, end] of Object.entries(ENDINGS)) {
  // A session without a CSRF token waits for one before every write.
  test.each(DIALOGS)(`${ending} stops a %s that waits for its token`, async (_, from, text) => {
    const view = await prepare(from, text);
    const token = Promise.withResolvers<void>();
    setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
    try {
      submit();
      await settle(server);
      expect(server.writes).toEqual([]);
      // nothing runs between the end and the token
      const ended = end(view.close);
      if (ending !== 'another caller' && ending !== 'a lost grant') token.resolve();
      await ended;
      token.resolve();
      await settle(server);
      expect(server.writes).toEqual([]);
      expect(server.faults).toEqual([]);
    } finally {
      setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
      await view.end();
    }
  });

  test.each(DIALOGS)(`${ending} leaves no %s to submit`, async (_, from, text) => {
    const view = await prepare(from, text);
    await end(view.close);
    await settle(server);
    submit();
    await settle(server);
    expect(server.writes).toEqual([]);
    expect(server.faults).toEqual([]);
    await view.end();
  });
}

test('the confirmed dialogs write once for the caller who confirmed them', async () => {
  for (const [, from, text] of DIALOGS) {
    const view = await prepare(from, text);
    server.holding = true;
    submit();
    submit();
    await settle(server);
    expect(server.writes, text).toHaveLength(1);
    server.releaseAll();
    await settle(server);
    expect(server.faults).toEqual([]);
    expect(toasts.items.some((t) => t.kind === 'error')).toBe(false);
    await view.end();
  }
});

test('the same caller types the confirmation again after a new read', async () => {
  const view = await prepare('page', 'Delete');
  await takeOver('server-admin', 'alice');
  await settle(server);
  expect(openDialog()?.querySelector('input')?.value).toBe('');
  submit();
  await settle(server);
  expect(server.writes).toEqual([]);
  await confirm();
  await settle(server);
  submit();
  await settle(server);
  expect(server.writes).toEqual(['DELETE /api/v1/datasets/wiki/backups/vault-alice/new-alice']);
  expect(server.faults).toEqual([]);
  await view.end();
});

test('a policy change answered after the tab closed reads nothing more', async () => {
  const view = await open('page', 'policies');
  server.holding = true;
  document.querySelector<HTMLInputElement>('[role=switch]')?.click();
  await settle(server);
  expect(server.writes).toHaveLength(1);
  await takeOver('read', 'alice');
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(server.faults).toEqual([]);
  await view.end();
});

test('a restore is followed again after the same caller is confirmed, and reported once', async () => {
  const view = await prepare('page', 'Restore');
  server.taskState = 'running';
  submit();
  await settle(server);
  const polls = () => server.log.filter((l) => l.startsWith('GET /api/v1/server/tasks/')).length;
  expect(polls()).toBe(1);
  void auth.recheck();
  await settle(server);
  vi.advanceTimersByTime(5000);
  await settle(server);
  expect(polls(), 'polls while the caller is read').toBe(1);
  server.taskState = 'done';
  server.answerRead();
  await settle(server);
  expect(polls()).toBe(2);
  expect(document.body.textContent).toContain(`/${DS} is ready.`);
  await takeOver('server-admin', 'alice');
  await settle(server);
  expect(toasts.items.filter((t) => t.text.startsWith('Restored'))).toHaveLength(1);
  await view.end();
});

test('the activity list shows no task of an earlier caller', async () => {
  const view = await open('page', 'activity');
  expect(shownNames()).toEqual(['alice']);
  // a list for Alice that is still on its way when Bob takes over
  server.honorsAbort = false;
  server.holding = true;
  vi.advanceTimersByTime(20_000);
  await settle(server);
  expect(server.waiting.map((w) => w.path)).toContain('/api/v1/server/tasks');
  server.holding = false;
  await takeOver('none');
  await settle(server);
  expect(shownNames()).toEqual([]);
  server.releaseAll();
  await settle(server);
  expect(shownNames()).toEqual([]);
  // the next caller's own list does not wait for the backoff of the last one
  await takeOver('read');
  await settle(server);
  expect(shownNames()).toEqual(['bob']);
  expect(server.faults).toEqual([]);
  await view.end();
});

test('a task opened by its link is not shown to the next caller', async () => {
  const view = await open('page', 'activity');
  location.url = new URL('http://localhost/ui/admin/backups?tab=activity&task=linked-alice');
  await settle(server);
  expect(document.querySelector('#tasks')?.textContent).toContain('backup-restore');
  server.caller = { name: 'bob', grant: 'none' };
  void auth.recheck();
  await settle(server);
  expect(document.querySelector('#tasks')?.textContent).toContain('backup-restore');
  server.answerRead();
  await settle(server);
  expect(document.querySelector('#tasks')?.textContent).not.toContain('backup-restore');
  await view.end();
});

const datasets = (id: string | null) =>
  (app.datasets = (
    id === null ? [] : [{ name: DS, id, type: 'persistent', head: 9, quads: 5 }]
  ) as typeof app.datasets);
test.each([
  ['another dataset takes', 'id-other'],
  ['no dataset has', null],
])('a replacement is not sent once %s the name', async (_, id) => {
  const view = await prepare('page', 'Restore');
  const field = () => openDialog()?.querySelector<HTMLInputElement>('input.mono');
  // the same dataset listed anew keeps the confirmation
  datasets('id-wiki');
  await settle(server);
  expect(field()?.value).toBe(DS);
  await whileWaiting(submit, () => datasets(id));
  expect(server.writes).toEqual([]);
  await view.end();
});

test('a replacement confirmed for one dataset is not submitted for the next', async () => {
  const view = await prepare('page', 'Restore');
  datasets('id-other');
  submit();
  await settle(server);
  expect(server.writes).toEqual([]);
  expect(openDialog()?.querySelector<HTMLInputElement>('input[placeholder=wiki]')?.value).toBe('');
  await confirm();
  await settle(server);
  submit();
  await settle(server);
  expect(server.writes).toHaveLength(1);
  await view.end();
});

test('a policy change is not sent after its editor closes', async () => {
  const view = await prepare('policies', 'Edit');
  await whileWaiting(submit, async () => {
    openDialog()?.querySelector<HTMLButtonElement>('[aria-label=Close]')?.click();
    await settle(server);
    expect(openDialog()).toBeUndefined();
  });
  expect(server.writes).toEqual([]);
  await view.end();
});

test('a late state of a task does not replace the one read after it', async () => {
  const view = await prepare('page', 'Restore');
  server.taskState = 'running';
  server.honorsAbort = false;
  submit();
  server.holding = true;
  await settle(server);
  server.holding = false;
  // the restore itself is answered, and its first poll is late
  while (server.waiting.some((w) => w.method === 'POST')) {
    server.holding = true;
    server.release(0);
    await settle(server);
    if (server.waiting.some((w) => w.path.startsWith('/api/v1/server/tasks/'))) break;
  }
  server.holding = false;
  expect(server.waiting.some((w) => w.path.startsWith('/api/v1/server/tasks/'))).toBe(true);
  server.taskState = 'done';
  await takeOver('server-admin', 'alice');
  await settle(server);
  expect(document.body.textContent).toContain(`/${DS} is ready.`);
  server.releaseAll();
  await settle(server);
  expect(document.body.textContent).toContain(`/${DS} is ready.`);
  expect(document.querySelector('[role=progressbar]')).toBeNull();
  await view.end();
});

test('following a task leaves no listener on its signal after each wait', async () => {
  const view = await open('page');
  server.taskState = 'running';
  const { signal } = new AbortController();
  const added = vi.spyOn(signal, 'addEventListener');
  const removed = vi.spyOn(signal, 'removeEventListener');
  const states: string[] = [];
  const done = followTask('1-alice', (t) => states.push(t.state), { signal });
  for (let i = 0; i < 3; i++) {
    await settle(server);
    if (i === 2) server.taskState = 'done';
    vi.advanceTimersByTime(700);
  }
  await done;
  expect(states).toEqual(['running', 'running', 'running', 'done']);
  // only the waits listen here, since the simulated server ends with each answer
  const waits = added.mock.calls.filter(([, , o]) => (o as AddEventListenerOptions)?.once);
  expect(waits).toHaveLength(3);
  for (const [, listener] of waits)
    expect(removed.mock.calls.some(([, l]) => l === listener)).toBe(true);
  await view.end();
});

test.each([
  ['the task list', 'activity', '/api/v1/server/tasks', ''],
  ['a linked task', 'activity', '/api/v1/server/tasks/linked-alice', '&task=linked-alice'],
  ['the backups', 'backups', '/api/v1/server/backups/repositories/vault-alice/backups', ''],
  ['the policies', 'policies', '/api/v1/server/backups/policies', ''],
])('%s that stays refused is not read again at once', async (_, from, path, link) => {
  const view = await open('page', from);
  const reads = () => server.log.filter((l) => l === `GET ${path}`).length;
  server.refuses = path;
  location.url = new URL(`http://localhost/ui/admin/backups?tab=${from}${link}`);
  await takeOver('server-admin', 'alice');
  await settle(server);
  vi.advanceTimersByTime(20_000);
  const before = reads();
  // each refusal has the caller read, and the answer is Alice every time
  for (let i = 0; i < 8; i++) {
    await settle(server);
    server.answerRead();
  }
  await settle(server);
  expect(reads() - before, 'reads while the clock stands still').toBeLessThanOrEqual(2);
  // the wait grows, and it ends once the server answers again
  for (let i = 0; i < 60; i++) {
    vi.advanceTimersByTime(1000);
    await settle(server);
    server.answerRead();
    await settle(server);
  }
  expect(reads() - before, 'reads in a minute').toBeLessThanOrEqual(12);
  server.refuses = null;
  const refused = reads();
  for (let i = 0; i < 70; i++) {
    vi.advanceTimersByTime(1000);
    await settle(server);
    server.answerRead();
  }
  expect(reads()).toBeGreaterThan(refused);
  await view.end();
});

test('a linked task is read for a confirmed caller only', async () => {
  const view = await open('page', 'activity');
  const reads = () => server.log.filter((l) => l === 'GET /api/v1/server/tasks/linked').length;
  await view.close();
  const { who } = auth;
  location.url = new URL('http://localhost/ui/admin/backups?tab=activity&task=linked');
  // the first lookup of a page load
  auth.who = null;
  void auth.load();
  const list = mount(TaskList, { target: document.body });
  try {
    await settle(server);
    expect(auth.who).toBeNull();
    expect(reads(), 'reads before the first answer').toBe(0);
    server.answerRead();
    await settle(server);
    expect(reads()).toBe(1);
    // signing out drops the caller, and the next one is not known yet
    void auth.logout();
    await settle(server);
    expect(auth.caller).toBeNull();
    expect(reads(), 'reads while signing out').toBe(1);
  } finally {
    await unmount(list);
    auth.who = who;
    await view.end();
  }
});

test.each(['closing', 'another dataset', 'another filter', 'the task leaving', 'the task ending'])(
  'a cancel in the task list is not sent after %s',
  async (change) => {
    const view = await open('page');
    await view.close();
    server.listState = 'running';
    const props: { dataset: string; filter?: () => boolean } = $state({ dataset: DS });
    const list = mount(TaskList, { target: document.body, props });
    let mounted = true;
    try {
      await settle(server);
      const cancel = named('Cancel task');
      expect(cancel).toBeDefined();
      await whileWaiting(
        () => cancel?.click(),
        async () => {
          if (change === 'another dataset') props.dataset = 'notes';
          else if (change === 'another filter') props.filter = () => false;
          else if (change === 'the task ending') {
            // the row stays, with the state that the feed read since
            server.listState = 'done';
            await taskFeed.refresh();
          } else if (change === 'the task leaving') {
            server.listState = 'done';
            taskFeed.tasks = [];
          } else {
            mounted = false;
            await unmount(list);
          }
          await settle(server);
        },
      );
      expect(server.writes).toEqual([]);
    } finally {
      if (mounted) await unmount(list);
      await view.end();
    }
  },
);

test('a cancel in the task list is sent while its task stays listed', async () => {
  const view = await open('page');
  await view.close();
  server.listState = 'running';
  const list = mount(TaskList, { target: document.body, props: { dataset: DS } });
  await settle(server);
  await whileWaiting(
    () => named('Cancel task')?.click(),
    () => taskFeed.refresh(),
  );
  expect(server.writes).toEqual(['POST /api/v1/server/tasks/listed-alice/cancel']);
  await unmount(list);
  await view.end();
});

const running = (id: string, dataset = DS) =>
  ({
    id,
    kind: 'backup',
    dataset,
    state: 'running',
    startedAt: AT,
    target: dataset,
    cancellable: true,
  }) as Task;
async function follow(task: Task) {
  const view = await open('page');
  await view.close();
  server.taskState = 'running';
  const props = $state({ task });
  const progress = mount(TaskProgress, { target: document.body, props });
  await settle(server);
  let mounted = true;
  const close = async () => {
    if (mounted) await unmount(progress);
    mounted = false;
  };
  return {
    props,
    close,
    async end() {
      await close();
      await view.end();
    },
  };
}

test.each(['closing', 'another task', 'a lost grant'])(
  'a cancel of the task that is followed is not sent after %s',
  async (change) => {
    const view = await follow(running('1-alice'));
    await whileWaiting(
      () => named('Cancel')?.click(),
      async () => {
        if (change === 'another task') view.props.task = running('2-alice');
        else if (change === 'closing') await view.close();
        else await takeOver('none', 'alice');
        await settle(server);
      },
    );
    expect(server.writes).toEqual([]);
    await view.end();
  },
);

test('a task is followed by the same caller only while they may read its dataset', async () => {
  const view = await follow(running('1-alice'));
  const polls = () => server.log.filter((l) => l === 'GET /api/v1/server/tasks/1-alice').length;
  await takeOver('read', 'alice');
  await settle(server);
  expect(document.body.textContent).toContain('1-alice');
  const before = polls();
  await takeOver('none', 'alice');
  await settle(server);
  vi.advanceTimersByTime(5000);
  await settle(server);
  expect(polls()).toBe(before);
  expect(document.body.textContent).not.toContain('1-alice');
  expect(server.faults).toEqual([]);
  await takeOver('read', 'alice');
  await settle(server);
  expect(polls()).toBeGreaterThan(before);
  await view.end();
});

test('a source task is cancelled once, and only for a confirmed caller', async () => {
  const view = await open('page');
  await view.close();
  const task = sourceTask({ id: '1-alice', state: 'running', cancellable: true });
  const props = $state({ task, cancellable: true });
  const card = mount(SourceTaskCard, { target: document.body, props });
  await settle(server);
  const cancel = () => buttons('Cancel')[0];
  void auth.recheck();
  // before the button shows that the caller is read again, and after
  cancel().click();
  await settle(server);
  cancel().click();
  await settle(server);
  expect(server.writes, 'while the caller is read').toEqual([]);
  server.answerRead();
  await settle(server);
  expect(server.writes, 'once the caller is confirmed').toEqual([]);
  await whileWaiting(
    () => {
      cancel().click();
      cancel().click();
    },
    () => {},
  );
  expect(server.writes).toEqual(['POST /api/v1/server/tasks/1-alice/cancel']);
  // the task can end while the token is awaited
  server.writes = [];
  await whileWaiting(
    () => cancel().click(),
    () => (props.cancellable = false),
  );
  expect(server.writes).toEqual([]);
  await unmount(card);
  await view.end();
});

test('a task is not followed by a caller who sees only some graphs of its dataset', async () => {
  const view = await follow(running('1-alice'));
  const polls = () => server.log.filter((l) => l === 'GET /api/v1/server/tasks/1-alice').length;
  await takeOver('read', 'alice');
  await settle(server);
  expect(document.body.textContent).toContain('1-alice');
  const before = polls();
  server.caller = { name: 'alice', grant: 'read', restricted: true };
  void auth.recheck();
  await settle(server);
  server.answerRead();
  await settle(server);
  vi.advanceTimersByTime(5000);
  await settle(server);
  expect(polls()).toBe(before);
  expect(document.body.textContent).not.toContain('1-alice');
  await view.end();
});

test('the task list goes with the access to whole datasets', async () => {
  const view = await open('page', 'activity');
  await takeOver('read', 'alice');
  await settle(server);
  expect(shownNames()).toEqual(['alice']);
  // the next list waits, so that only the change of the grants can clear the page
  server.holding = true;
  server.caller = { name: 'alice', grant: 'read', restricted: true };
  void auth.recheck();
  await settle(server);
  server.answerRead();
  await settle(server);
  expect(document.querySelector('.tasks li')).toBeNull();
  await view.end();
});

test('a task that is followed is cancelled by administrators of its dataset only', async () => {
  const view = await follow(running('1-alice'));
  await takeOver('admin', 'alice');
  await settle(server);
  const cancel = named('Cancel') as HTMLButtonElement;
  expect(cancel.disabled).toBe(false);
  await takeOver('read', 'alice');
  // before the button goes, and after
  cancel.click();
  await settle(server);
  cancel.click();
  await settle(server);
  expect(document.body.textContent).toContain('1-alice');
  expect(named('Cancel')).toBeUndefined();
  expect(server.writes).toEqual([]);
  await view.end();
});
