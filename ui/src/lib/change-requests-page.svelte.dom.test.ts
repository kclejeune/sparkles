// Randomized action sequences over the Change requests page, while the dataset, the filter and
// the caller change, a branch moves and the server answers late (`auth-sim.ts`).
//
// Every title, cursor and typed text names its dataset and caller, so nothing of one view can
// be shown in another or be sent from it unnoticed.

import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { mount, unmount } from 'svelte';
import { afterAll, beforeAll, beforeEach, expect, test, vi } from 'vitest';
import { setAuthHooks } from './api';
import { toasts } from './app.svelte';
import { auth } from './auth.svelte';
import {
  buttons,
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
  type Grant,
  type Request,
  type SimAction,
} from './auth-sim';
import type { ChangeRequest, Vocabulary, VocabularyRole } from './change-requests';
import Page from '../routes/workbench/change-requests/+page.svelte';

const DATASETS = ['wiki', 'notes'];
const AT = '2026-01-01T00:00:00Z';
const at = (ds: string) =>
  new URL(`http://localhost/ui/workbench/change-requests${ds && `?ds=${ds}`}`);
const location = $state({ url: at('wiki') });
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({
  page: {
    params: {},
    get url() {
      return location.url;
    },
  },
}));
const shownDs = () => location.url.searchParams.get('ds') ?? '';
const shownFilter = () =>
  [...document.querySelectorAll('select')].find((s) => s.options[0]?.value === 'open')?.value ??
  'open';

const stamp = { by: 'user:x', at: AT };

class RequestServer extends SimServer {
  writes: string[] = [];
  /** Whether every read of the lists answers 401, although the caller stays signed in. */
  refuses = false;
  /** Whether the target moves just before a merge arrives. */
  moves = false;
  /** The text of each review that arrived. */
  reviews: (string | undefined)[] = [];
  log: string[] = [];
  /** The source commit of every request, which a push moves. */
  head = 4;
  /** The dataset, the caller and the request under the last press. */
  consent: string | null = null;
  /** The view of a write that has not been answered: a second one there is a repeat. */
  pending = new Map<Request, string>();
  /** Counts what retires a request in flight: a new dataset, filter or caller. */
  view = 0;

  constructor() {
    super(DATASETS);
  }

  #request(id: string, ds: string, by: string, events = false): ChangeRequest {
    const approved = id.startsWith('b');
    const yourRoles: VocabularyRole[] =
      by === 'alice' ? ['editor', 'reviewer', 'approver'] : ['reviewer'];
    return {
      id,
      vocabulary: 'onto',
      dataset: ds,
      source: 'dev',
      sourceId: 's',
      sourceHead: this.head,
      sourceGone: false,
      target: 'main',
      targetId: 't',
      title: `Request ${id} by-${by}`,
      description: '',
      author: 'user:ed',
      created: AT,
      updated: AT,
      status: 'review',
      state: approved ? 'approved' : 'review',
      approvals: { approvedBy: [], changesBy: [], required: 1, approved },
      merging: false,
      yourRoles,
      eventCount: 0,
      ...(events ? { events: [] } : {}),
    };
  }

  protected answer(r: Request): Response {
    const { method, path, url } = r;
    const { confirmed } = this;
    const by = confirmed?.name ?? 'nobody';
    const line = `${method} ${path}`;
    this.log.push(line);
    if (path.endsWith('/diff')) {
      const ds = path.split('/')[4];
      if (!confirmed) this.faults.push(`${line} for ${by}`);
      if (!may(confirmed, 'read')) return reply({ error: 'refused' }, 403);
      const to = Number(url.searchParams.get('to')?.match(/\d+/)?.[0] ?? this.head);
      const quad = { op: '+', subject: `<urn:by-${by}>`, predicate: '<urn:p>', object: '<urn:o>' };
      return reply({
        dataset: ds,
        datasetId: ds,
        from: { selector: 'head', commit: { seq: 2 } },
        to: { selector: 'head', commit: { seq: to } },
        added: 1,
        removed: 0,
        method: 'log',
        quads: [{ ...quad, graph: null }],
      });
    }
    const [, , , , ds, kind, id, verb] = path.split('/');
    const isPrefixes = kind === 'settings' && id === 'prefixes';
    if (this.refuses && !isPrefixes) return reply({ error: 'sign in' }, 401);
    if (isPrefixes) return reply({ prefixes: {} });
    if (!confirmed) this.faults.push(`${line} for ${by}`);
    // the page asks, and the server decides
    if (!may(confirmed, 'read')) {
      if (method !== 'GET') this.faults.push(`${line} without access`);
      return reply({ error: 'refused' }, 403);
    }
    if (ds !== shownDs()) this.faults.push(`${line} from the page of ${shownDs()}`);
    if (id && !id.endsWith(`-${ds}`)) this.faults.push(`${line} of another dataset`);
    if (kind === 'vocabularies') {
      const vocabulary: Vocabulary = {
        id: 'onto',
        title: `Onto by-${by}`,
        dataset: ds,
        branch: 'main',
        branchId: 'm',
        graphs: [],
        editors: [],
        reviewers: [],
        approvers: [],
        requiredApprovals: 1,
        revision: 1,
        created: stamp,
        modified: stamp,
        yourRoles: ['editor'],
      };
      return reply({ vocabularies: [vocabulary] });
    }
    if (method === 'GET') {
      if (id) return reply(this.#request(id, ds, by, true));
      const cursor = [ds, by, url.searchParams.get('state')].join(' ');
      const after = url.searchParams.get('after');
      if (after && after !== cursor) this.faults.push(`${line} after ${after}, not ${cursor}`);
      return reply({
        changeRequests: (after ? ['c', 'd'] : ['a', 'b']).map((n) =>
          this.#request(`${n}-${ds}`, ds, by),
        ),
        next: after ? null : cursor,
      });
    }

    this.writes.push(line);
    const view = `${this.view} ${id ? 'act' : 'create'}`;
    for (const w of this.pending.keys())
      if (!this.waiting.some((x) => x.path === w.path && x.method === w.method))
        this.pending.delete(w);
    if ([...this.pending.values()].includes(view)) this.faults.push(`${line} sent twice`);
    if (this.holding) this.pending.set(r, view);
    const pressed = [by, ds, ...(id ? [id] : [])].join(' ');
    if (this.consent !== pressed) this.faults.push(`${line} for ${pressed}, not ${this.consent}`);
    const text = r.body as { body?: string; title?: string; verdict?: string; head?: number };
    if (verb === 'reviews') this.reviews.push(text.body);
    const typed = text.body ?? text.title;
    if (typed && typed !== `text of ${pressed}`) this.faults.push(`${line} with the ${typed}`);
    if (text.verdict === 'approve' || verb === 'merge') {
      const seen = document
        .querySelector('.diff-summary')
        ?.textContent?.match(/dev \(commit\s+(\d+)/);
      if (text.verdict === 'approve' && Number(seen?.[1]) !== text.head)
        this.faults.push(`${line} at ${text.head}, with ${seen?.[1]} shown`);
    }
    if (verb === 'merge' && this.moves) return reply({ error: 'moved', code: 'head-moved' }, 409);
    return id ? reply({}) : reply(this.#request(`new-${ds}`, ds, by));
  }
}

let server = new RequestServer();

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
beforeEach(() => document.body.replaceChildren());

async function open() {
  server = new RequestServer();
  toasts.items = [];
  location.url = at('wiki');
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

const detail = () => document.querySelector('section[aria-label^="Change request"]');
const openId = () => detail()?.querySelector('h2')?.textContent?.split(' ')[1];

function press(text: string) {
  const button = buttons(text)[0];
  if (!button || button.disabled) return;
  const id = button.closest('section') === detail() ? openId() : undefined;
  server.consent = [server.confirmed?.name, shownDs(), ...(id ? [id] : [])].join(' ');
  button.click();
}
const pick = (nth: number) =>
  document.querySelectorAll<HTMLButtonElement>('tbody button')[nth]?.click();
const field = (label: string) =>
  [...document.querySelectorAll('label')]
    .find((l) => l.textContent?.trim().startsWith(label))
    ?.querySelector<HTMLInputElement>('input, textarea');
/** Type what names the caller, the dataset and the open request. */
function write(what: 'review' | 'draft') {
  const by = server.confirmed?.name;
  if (!by) return;
  if (what === 'review') return type(field('Review'), `text of ${by} ${shownDs()} ${openId()}`);
  type(field('Source branch'), 'dev');
  type(field('Title'), `text of ${by} ${shownDs()}`);
}
const ACTS = ['Comment', 'Approve', 'Ask for changes', 'Merge', 'Reject'] as const;

type Action =
  | SimAction
  | { do: 'pick' | 'filter'; nth: number }
  | { do: 'press'; text: string }
  /** Two buttons pressed before the page shows what the first one did. */
  | { do: 'both'; texts: [string, string] }
  | { do: 'write'; what: 'review' | 'draft' }
  | { do: 'dataset' | 'move' };

const actions = gen.array(
  gen.frequency([
    ...simActions(['server-admin', 'admin', 'write', 'read', 'none']),
    [2, gen.constant({ do: 'dataset' })],
    [1, gen.constant({ do: 'move' })],
    [8, gen.record({ do: gen.constant('pick'), nth: gen.int(0, 3) })],
    [1, gen.record({ do: gen.constant('filter'), nth: gen.int(0, 2) })],
    [4, gen.record({ do: gen.constant('write'), what: gen.constantFrom('review', 'draft') })],
    [
      2,
      gen.record({
        do: gen.constant('both'),
        texts: gen.tuple(gen.constantFrom(...ACTS), gen.constantFrom(...ACTS)),
      }),
    ],
    [
      10,
      gen.record({
        do: gen.constant('press'),
        text: gen.constantFrom(...ACTS, 'More', 'Open request', 'Refresh diff'),
      }),
    ],
  ] as [number, ReturnType<typeof gen.constant<Action>>][]),
  { minLength: 1, maxLength: 40 },
);

async function step(action: Action) {
  const reads = server.reads.length;
  switch (action.do) {
    case 'dataset':
      location.url = at(shownDs() === 'wiki' ? 'notes' : 'wiki');
      server.view++;
      break;
    case 'move':
      server.head++;
      break;
    case 'pick':
      pick(action.nth);
      break;
    case 'filter':
      choose(
        [...document.querySelectorAll('select')].find((s) => s.options[0]?.value === 'open'),
        action.nth,
      );
      server.view++;
      break;
    case 'press':
      press(action.text);
      break;
    case 'both':
      action.texts.forEach(press);
      break;
    case 'write':
      write(action.what);
      break;
    default:
      await simulate(server, action);
  }
  if (server.reads.length !== reads) server.view++;
  await settle(server);
}

function check() {
  expect(server.faults).toEqual([]);
  const now = server.confirmed;
  const text = document.body.textContent ?? '';
  const other = shownDs() === 'wiki' ? 'notes' : 'wiki';
  expect(text, `what ${shownDs()} shows`).not.toMatch(new RegExp(`-${other}\\b`));
  if (!now) return;
  for (const name of ['alice', 'bob', 'nobody'])
    if (name !== now.name || !may(now, 'read'))
      expect(text, `what ${now.name} is shown`).not.toContain(`by-${name}`);
  const typed = [...document.querySelectorAll<HTMLInputElement>('input, textarea')]
    .map((i) => i.value)
    .filter((v) => v.startsWith('text of'));
  for (const t of typed) expect(t).toContain(`text of ${now.name} ${shownDs()}`);
  const rows = [...document.querySelectorAll('tbody button')].map((b) => b.textContent);
  expect(new Set(rows).size, 'rows shown twice').toBe(rows.length);
}

propTest(
  'the change requests page reads and decides only what the present caller sees',
  { ...simOptions, maxRuns: 40 },
  property(actions, gen.bool(0.7), async (sequence, honorsAbort, cx) => {
    const page = await open();
    server.honorsAbort = honorsAbort;
    try {
      for (const action of sequence) {
        const { length } = server.writes;
        await step(action);
        if (server.writes.length > length) cx.collect('written');
        check();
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
  ['a lost grant', () => takeOver('none', 'alice')],
  ['another dataset', async () => void (location.url = at('notes'))],
  ['the page closing', (close) => close()],
];
/** Open request `a`, or `b`, which is approved, with every field filled in. */
async function review(nth = 0) {
  const page = await open();
  pick(nth);
  await settle(server);
  write('review');
  write('draft');
  await settle(server);
  return page;
}
const SENT = [...ACTS, 'Open request'] as const;

for (const [ending, end] of ENDINGS)
  test.each(SENT)(`${ending} stops “%s” before it is sent`, async (text) => {
    const page = await review(1);
    const token = Promise.withResolvers<void>();
    setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
    try {
      press(text);
      await settle(server);
      expect(server.writes).toEqual([]);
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

test('no other decision is sent while an approval checks its revisions', async () => {
  const page = await review();
  server.holding = true;
  press('Approve');
  await settle(server);
  expect(server.waiting.map((w) => w.path)).toEqual(['/api/v1/datasets/wiki/diff']);
  for (const text of ['Ask for changes', 'Comment', 'Reject', 'Approve']) press(text);
  await settle(server);
  expect(server.writes).toEqual([]);
  server.releaseAll();
  await settle(server);
  expect(server.writes).toEqual(['POST /api/v1/datasets/wiki/change-requests/a-wiki/reviews']);
  await page.end();
});

test('an opened request leaves no draft behind, whatever the page shows by then', async () => {
  const page = await review();
  server.holding = true;
  press('Open request');
  await settle(server);
  choose(document.querySelectorAll('select')[0], 2);
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(server.writes).toHaveLength(1);
  expect(field('Title')?.value).toBe('');
  expect(toasts.items.map((t) => t.text)).toEqual(['Change request opened']);
  await page.end();
});

test('an action is read back in the list and in its request, not in the one opened since', async () => {
  const lists = () =>
    server.log.filter((l) => l === 'GET /api/v1/datasets/wiki/change-requests').length;
  const page = await review();
  server.holding = true;
  press('Comment');
  await settle(server);
  server.holding = false;
  pick(1);
  await settle(server);
  expect(openId()).toBe('b-wiki');
  write('review');
  const before = lists();
  server.releaseAll();
  await settle(server);
  expect(lists()).toBe(before + 1);
  expect(openId()).toBe('b-wiki');
  expect(field('Review')?.value).toBe('text of alice wiki b-wiki');
  await page.end();
});

test('a new read of the same caller keeps the request and the review that is being typed', async () => {
  const page = await review();
  await takeOver('admin', 'alice');
  await settle(server);
  expect(openId()).toBe('a-wiki');
  expect(field('Review')?.value).toBe('text of alice wiki a-wiki');
  expect(field('Title')?.value).toBe('text of alice wiki');
  press('Comment');
  await settle(server);
  expect(server.writes).toHaveLength(1);
  expect(server.faults).toEqual([]);
  await page.end();
});

test('a warning about one request is not shown on another', async () => {
  const page = await review();
  server.head++;
  press('Approve');
  await settle(server);
  const warning = 'A branch moved.';
  expect(detail()?.textContent).toContain(warning);
  pick(1);
  await settle(server);
  expect(detail()?.textContent).not.toContain(warning);
  await page.end();
});

test.each([
  ['Approve', 'Reject', 'Approved'],
  ['Approve', 'Comment', 'Approved'],
  ['Reject', 'Approve', 'Closed'],
  ['Comment', 'Ask for changes', 'Commented'],
])('“%s” and “%s” pressed at once send the first', async (first, second, done) => {
  const page = await review();
  press(first);
  press(second);
  server.holding = true;
  await settle(server);
  while (server.waiting.length) {
    server.release(0);
    await settle(server);
  }
  expect(server.writes).toHaveLength(1);
  expect(toasts.items.map((t) => t.text)).toEqual([done]);
  expect(server.faults).toEqual([]);
  await page.end();
});

test('a draft typed while an earlier one is opened stays', async () => {
  const page = await review();
  server.holding = true;
  press('Open request');
  await settle(server);
  choose(document.querySelectorAll('select')[0], 2);
  await settle(server);
  type(field('Title'), 'the next one');
  server.releaseAll();
  await settle(server);
  expect(server.writes).toHaveLength(1);
  expect(field('Title')?.value).toBe('the next one');
  await page.end();
});

test('a review sent by one caller does not clear the same text of the next', async () => {
  const page = await review();
  type(field('Review'), 'looks right');
  await settle(server);
  server.honorsAbort = false;
  server.holding = true;
  press('Comment');
  await settle(server);
  expect(server.waiting).toHaveLength(1);
  server.holding = false;
  await takeOver('admin', 'bob');
  await settle(server);
  pick(0);
  await settle(server);
  expect(openId()).toBe('a-wiki');
  type(field('Review'), 'looks right');
  server.releaseAll();
  await settle(server);
  expect(field('Review')?.value).toBe('looks right');
  await page.end();
});

test('a stalled check of revisions holds back no decision on another dataset', async () => {
  const page = await review();
  server.honorsAbort = false;
  server.holding = true;
  press('Approve');
  await settle(server);
  expect(server.waiting.map((w) => w.path)).toEqual(['/api/v1/datasets/wiki/diff']);
  server.holding = false;
  location.url = at('notes');
  await settle(server);
  pick(0);
  await settle(server);
  press('Reject');
  await settle(server);
  expect(server.writes).toEqual(['PATCH /api/v1/datasets/notes/change-requests/a-notes']);
  server.releaseAll();
  await settle(server);
  expect(server.writes).toHaveLength(1);
  expect(server.faults).toEqual([]);
  await page.end();
});

test('a warning for one caller is not shown to the next on the same request', async () => {
  const page = await review();
  server.head++;
  press('Approve');
  await settle(server);
  expect(detail()?.textContent).toContain('A branch moved.');
  await takeOver('admin', 'bob');
  await settle(server);
  pick(0);
  await settle(server);
  expect(openId()).toBe('a-wiki');
  expect(detail()?.textContent).not.toContain('A branch moved.');
  await page.end();
});

test('an approval submits the review as it was when Approve was pressed', async () => {
  const page = await review();
  server.holding = true;
  press('Approve');
  await settle(server);
  expect(server.waiting.map((w) => w.path)).toEqual(['/api/v1/datasets/wiki/diff']);
  type(field('Review'), 'typed while the revisions are checked');
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(server.reviews).toEqual(['text of alice wiki a-wiki']);
  expect(server.faults).toEqual([]);
  // what was typed since then was not submitted
  expect(field('Review')?.value).toBe('typed while the revisions are checked');
  await page.end();
});

test.each([
  ['Reject', 0, 'text of alice wiki a-wiki'],
  ['Merge', 1, 'text of alice wiki b-wiki'],
  ['Comment', 0, ''],
  ['Approve', 0, ''],
])('“%s” clears only a review that it submits', async (text, nth, left) => {
  const page = await review(nth);
  press(text);
  await settle(server);
  expect(server.writes).toHaveLength(1);
  expect(server.reviews).toHaveLength(left ? 0 : 1);
  expect(field('Review')?.value).toBe(left);
  await page.end();
});

test('a caller who loses access keeps nothing, also while the reads wait after refusals', async () => {
  const page = await review();
  // the first refusal finds the same caller, and the second one that the grants are gone
  for (const grant of ['server-admin', 'none'] as const) {
    server.caller = { name: 'alice', grant };
    void auth.unauthorized();
    await settle(server);
    server.answerRead();
    await settle(server);
  }
  expect(detail()).toBeNull();
  expect(document.body.textContent).not.toContain('by-alice');
  // and with refusals that go on, nothing is read in a loop
  server.refuses = true;
  void auth.recheck();
  await settle(server);
  const before = server.log.length;
  for (let i = 0; i < 8; i++) {
    server.answerRead();
    await settle(server);
  }
  expect(server.log.length - before).toBeLessThanOrEqual(6);
  expect(document.body.textContent).not.toContain('by-alice');
  await page.end();
});

test.each([
  ['Approve', 0, 'before the check'],
  ['Merge', 1, 'before the check'],
  ['Merge', 1, 'before the merge'],
] as const)('“%s” on request %i keeps the review when a branch moved %s', async (text, nth, at) => {
  const page = await review(nth);
  const id = openId();
  if (at === 'before the check') server.head++;
  server.moves = at === 'before the merge';
  server.holding = true;
  press(text);
  await settle(server);
  if (at === 'before the merge') {
    server.release();
    await settle(server);
    expect(server.writes).toHaveLength(1);
  }
  type(field('Review'), 'typed since the press');
  await settle(server);
  server.holding = false;
  server.releaseAll();
  await settle(server);
  expect(openId()).toBe(id);
  expect(detail()?.textContent).toContain('A branch moved.');
  expect(field('Review')?.value).toBe('typed since the press');
  expect(server.reviews).toEqual([]);
  // another request starts with an empty one
  pick(1 - nth);
  await settle(server);
  expect(field('Review')?.value).toBe('');
  await page.end();
});
