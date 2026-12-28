// Randomized action sequences over the Branches panel and its dialogs, while the page changes
// the dataset, the caller changes and the server answers late (`auth-sim.ts`).
//
// Every branch carries the name of its dataset, and the commit numbers of a merge preview
// name the dataset, the pair of branches and the caller it was made for.

import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { mount, unmount } from 'svelte';
import { afterAll, beforeAll, beforeEach, expect, test, vi } from 'vitest';
import { setAuthHooks, type Branch } from './api';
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
import BranchesPanel from './components/BranchesPanel.svelte';

const DATASETS = ['wiki', 'notes'];
const AT = '2026-01-01T00:00:00Z';
const branch = (name: string, upstream: string | null): Branch => ({
  name,
  id: name,
  ordinal: 0,
  head: 1,
  modified: AT,
  from: null,
  upstream,
  mergeBase: null,
  ahead: 0,
  behind: 0,
  protected: false,
  note: null,
  created: AT,
  storage: { linked: false, ownBytes: 1, heldBytes: 0 },
});
/** Merging into `hot` has conflicts, which open the merge page. */
const branchesOf = (ds: string) => [
  branch('main', null),
  branch(`dev-${ds}`, 'main'),
  branch(`hot-${ds}`, `dev-${ds}`),
];

/** What the page around the panel holds. */
let view = $state({ name: 'wiki', branch: 'main' });
let mounted = false;
const openDialog = () => [...document.querySelectorAll('dialog')].find((d) => d.open);

vi.mock('$app/navigation', () => ({
  goto: (to: string) => {
    // a refused session opens the sign-in page
    if (to.startsWith('/ui/login')) return;
    if (!mounted) server.faults.push(`${to} opened after the panel closed`);
    else if (!to.includes(`/${view.name}/`)) server.faults.push(`${to} opened on ${view.name}`);
    else if (!/\?source=(dev|hot)-\w+&target=[\w-]+$/.test(to))
      server.faults.push(`${to} names no branches`);
    else if (!openDialog()) server.faults.push(`${to} opened without a dialog`);
    else if (!server.confirmed) server.faults.push(`${to} opened for nobody`);
    server.opened++;
  },
}));

class BranchServer extends SimServer {
  writes: string[] = [];
  opened = 0;
  /** What the user pressed the button of a write on: `caller dataset`. */
  consent: string | null = null;
  #previews: string[] = [];

  constructor() {
    super(DATASETS);
  }

  /** The commit number that stands for one preview, from 1000. */
  preview(ds: string, source: string, target: string, by: string): number {
    const key = [ds, source, target, by].join(' ');
    if (!this.#previews.includes(key)) this.#previews.push(key);
    return 1000 + this.#previews.indexOf(key);
  }
  previewed = (seq: number) => this.#previews[seq - 1000]?.split(' ') ?? [];

  protected answer(r: Request): Response {
    const { method, path } = r;
    const [, , , , ds, kind, name] = path.split('/');
    const by = this.confirmed?.name ?? 'nobody';
    const line = `${method} ${path}`;
    const body = r.body as Record<string, unknown> | null;
    const isPreview = kind === 'merge' && body?.dryRun === true;
    if (!may(this.confirmed, kind === 'branches' ? 'admin' : isPreview ? 'read' : 'write'))
      this.faults.push(`${line} for ${by}`);
    const source = String(body?.source ?? r.url.searchParams.get('source') ?? '');
    const target = String(body?.target ?? r.url.searchParams.get('target') ?? '');
    if (ds !== view.name) this.faults.push(`${line} from the page of ${view.name}`);
    for (const b of [name, source, target])
      if (b && b !== 'main' && !b.endsWith(`-${ds}`)) this.faults.push(`${line} names ${b}`);

    const seq = this.preview(ds, source, target, by);
    const outcome = {
      source: { branch: source, seq },
      target: { branch: target, seq },
      base: { branch: 'main', seq: 1 },
      changes: { inserted: 1, deleted: 0 },
      conflictCount: 0,
    };
    if (isPreview)
      return reply({
        dryRun: true,
        merge: { ...outcome, conflictCount: target.startsWith('hot') ? 1 : 0 },
      });
    this.writes.push(line);
    if (this.consent !== `${by} ${ds}`)
      this.faults.push(`${line} for ${by}, pressed for ${this.consent}`);
    if (kind === 'merge') {
      const expected = (r.body as { expect: { source: number } }).expect.source;
      if (expected !== seq) this.faults.push(`${line} of the preview ${this.previewed(expected)}`);
      return reply(outcome);
    }
    if (method === 'DELETE')
      return r.url.searchParams.has('force') || !name.startsWith('dev')
        ? reply(null, 204)
        : reply({ error: 'has unmerged commits', code: 'unmerged' }, 409);
    return reply({ ...branch(String(body?.name ?? name), 'main'), grantsChanged: 1 });
  }
}

let server = new BranchServer();
let changes = 0;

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
  server = new BranchServer();
  toasts.items = [];
  changes = 0;
  view = { name: 'wiki', branch: 'main' };
  await signIn(server);
  const timers = vi.getTimerCount();
  const component = mount(BranchesPanel, {
    target: document.body,
    props: {
      get name() {
        return view.name;
      },
      get list() {
        return branchesOf(view.name);
      },
      get current() {
        return view.branch;
      },
      get canEdit() {
        return auth.can(view.name, 'admin');
      },
      get canMerge() {
        return auth.can(view.name, 'write');
      },
      onchange: () => {
        changes++;
        if (!mounted || !server.confirmed) server.faults.push('the page read again');
      },
      onselect: (name: string) => {
        const known = name === 'main' || name.endsWith(`-${view.name}`);
        if (!mounted || !known) server.faults.push(`${name} chosen on ${view.name}`);
        view.branch = name;
      },
    },
  });
  mounted = true;
  await settle(server);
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

const labelled = (text: string, root: ParentNode = document) =>
  [...root.querySelectorAll<HTMLButtonElement>('button')].filter((b) =>
    (b.getAttribute('aria-label') ?? b.textContent ?? '').trim().startsWith(text),
  );

/** Press a button. A write goes only to the dataset and the caller of its last press. */
function press(target: HTMLButtonElement | undefined) {
  if (!target || target.disabled) return;
  server.consent = `${server.confirmed?.name} ${view.name}`;
  target.click();
}
const submit = () =>
  press(openDialog()?.querySelector<HTMLButtonElement>('.actions .primary, .actions .solid')!);
/** Fill in the open dialog or form with a branch name. */
const fill = (name: string) =>
  type(
    (openDialog() ?? document.querySelector('form.create'))?.querySelector('input.mono'),
    `${name}-${view.name}`,
  );
const retarget = (nth: number) => choose(openDialog()?.querySelector('select'), nth);

type Action =
  | SimAction
  | { do: 'dataset' | 'fill' | 'submit' | 'create' | 'close' | 'race' }
  | { do: 'open'; text: string; nth: number }
  | { do: 'protect' | 'target'; nth: number };

const actions = gen.array(
  gen.frequency([
    ...simActions(['server-admin', 'admin', 'admin', 'write', 'read']),
    [3, gen.constant({ do: 'dataset' })],
    [
      10,
      gen.record({
        do: gen.constant('open'),
        text: gen.constantFrom('Merge', 'Merge', 'Rename', 'Delete', 'New branch', 'Cancel'),
        nth: gen.int(0, 1),
      }),
    ],
    [3, gen.record({ do: gen.constant('target'), nth: gen.int(0, 1) })],
    [3, gen.constant({ do: 'fill' })],
    [7, gen.constant({ do: 'submit' })],
    [2, gen.constant({ do: 'create' })],
    [2, gen.constant({ do: 'race' })],
    [2, gen.constant({ do: 'close' })],
    [1, gen.record({ do: gen.constant('protect'), nth: gen.int(0, 2) })],
  ] as [number, ReturnType<typeof gen.constant<Action>>][]),
  { minLength: 1, maxLength: 40 },
);

async function step(action: Action) {
  switch (action.do) {
    case 'dataset':
      view = { name: view.name === 'wiki' ? 'notes' : 'wiki', branch: 'main' };
      break;
    case 'race': {
      // the page names the other dataset, and the press comes before the panel shows it
      const consent = `${server.confirmed?.name} ${view.name}`;
      view = { name: view.name === 'wiki' ? 'notes' : 'wiki', branch: 'main' };
      submit();
      server.consent = consent;
      break;
    }
    case 'open': {
      const found = labelled(action.text, openDialog() ?? document);
      press(found[action.nth % found.length || 0]);
      break;
    }
    case 'target':
      retarget(action.nth);
      break;
    case 'fill':
      fill('new');
      break;
    case 'submit':
      submit();
      break;
    case 'create':
      press(buttons('Create')[0]);
      break;
    case 'close':
      openDialog()?.querySelector<HTMLButtonElement>('[aria-label=Close]')?.click();
      break;
    case 'protect':
      press(labelled('Protect')[action.nth]);
      break;
    default:
      await simulate(server, action);
  }
  await settle(server);
}

function check() {
  const now = server.confirmed;
  expect(server.faults).toEqual([]);
  const other = view.name === 'wiki' ? 'notes' : 'wiki';
  const text = document.body.textContent ?? '';
  expect(text, `what ${view.name} shows`).not.toMatch(new RegExp(`-${other}\\b`));
  const dialog = openDialog();
  if (dialog && now && !may(now, 'write')) expect.fail(`${dialog.textContent} for ${now.name}`);
  const shown = dialog?.textContent?.match(/@(\d{4})/)?.[1];
  if (!shown || !now) return;
  const [ds, source, target, by] = server.previewed(Number(shown));
  expect([ds, by], 'whose preview is shown').toEqual([view.name, now.name]);
  expect(dialog?.textContent).toContain(`Merge ${source} into`);
  if (buttons(`Merge into ${target}`, dialog).length === 0)
    expect(labelled('Merge into', dialog), 'a merge of another preview').toEqual([]);
}

propTest(
  'the branches panel changes and shows only the dataset and caller on the page',
  { ...simOptions, maxRuns: 80 },
  property(actions, gen.bool(0.7), async (sequence, honorsAbort, cx) => {
    const panel = await open();
    server.honorsAbort = honorsAbort;
    try {
      for (const action of sequence) {
        const { length } = server.writes;
        await step(action);
        if (server.writes.length > length) cx.collect('written');
        check();
      }
      const left = await panel.end();
      expect(server.faults).toEqual([]);
      expect(left.requests, 'requests after the panel closed').toBe(0);
      expect(left.timers, 'timers after the panel closed').toBeLessThanOrEqual(0);
    } finally {
      await panel.end();
    }
  }).cover('written', 1),
);

const takeOver = async (grant: Grant, name: 'alice' | 'bob' = 'bob') => {
  server.caller = { name, grant };
  void auth.recheck();
  await settle(server);
  server.answerRead();
};
const toNotes = async () => void (view = { name: 'notes', branch: 'main' });
const ENDINGS = {
  'another caller': () => takeOver('server-admin'),
  'a new read of the caller': async () => void auth.recheck(),
  'a lost grant': () => takeOver('read', 'alice'),
  'another dataset': toNotes,
  'the panel closing': (close: () => Promise<void>) => close(),
};
const WRITES = ['Rename', 'Delete', 'Merge', 'New branch'] as const;
const send = () => (openDialog() ? submit() : press(buttons('Create')[0]));

async function prepare(text: string) {
  const panel = await open();
  labelled(text)[0].click();
  await settle(server);
  if (text !== 'Merge' && text !== 'Delete') fill('new');
  await settle(server);
  return panel;
}

for (const [ending, end] of Object.entries(ENDINGS))
  test.each(WRITES)(`${ending} stops “%s” before it is sent`, async (text) => {
    const panel = await prepare(text);
    const token = Promise.withResolvers<void>();
    setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
    try {
      send();
      await settle(server);
      await end(panel.close);
      await settle(server);
      token.resolve();
      await settle(server);
      expect(server.writes).toEqual([]);
      expect(server.faults).toEqual([]);
    } finally {
      setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
      await panel.end();
    }
  });

test.each(WRITES)('“%s” is sent once and the page reads the branches again', async (text) => {
  const panel = await prepare(text);
  server.holding = true;
  send();
  send();
  await settle(server);
  expect(server.writes).toHaveLength(1);
  server.releaseAll();
  await settle(server);
  if (text === 'Delete') {
    // the first answer names the unmerged commits, and only the second press deletes them
    expect(changes).toBe(0);
    submit();
    await settle(server);
  }
  expect(changes).toBe(1);
  expect(openDialog()).toBeUndefined();
  expect(server.faults).toEqual([]);
  await panel.end();
});

test.each(['Rename', 'Delete'])('a closed “%s” dialog stays closed when it fails', async (text) => {
  const panel = await prepare(text);
  server.holding = true;
  submit();
  await settle(server);
  buttons('Cancel', openDialog())[0].click();
  await settle(server);
  server.release(0, 500);
  await settle(server);
  expect(openDialog()).toBeUndefined();
  expect(toasts.items.map((t) => t.kind)).toEqual(['error']);
  await panel.end();
});

test('a preview that finds conflicts after the dialog closed opens nothing', async () => {
  const panel = await open();
  server.honorsAbort = false;
  labelled('Merge')[0].click();
  await settle(server);
  server.holding = true;
  retarget(1);
  await settle(server);
  expect(server.waiting).toHaveLength(1);
  buttons('Close', openDialog())[0].click();
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(server.opened).toBe(0);
  // while the dialog is open, it does open the merge page
  labelled('Merge')[0].click();
  await settle(server);
  retarget(1);
  await settle(server);
  expect(server.opened).toBe(1);
  expect(server.faults).toEqual([]);
  await panel.end();
});

test('a merge reports the branches it was sent for', async () => {
  const panel = await prepare('Merge');
  server.holding = true;
  submit();
  await settle(server);
  expect(openDialog()?.querySelector('select')?.disabled).toBe(true);
  await toNotes();
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(toasts.items.map((t) => t.text)).toEqual(['Merged dev-wiki into main']);
  expect(changes).toBe(0);
  expect(server.faults).toEqual([]);
  await panel.end();
});

test('a change answered while the caller is read again is read back afterwards', async () => {
  const panel = await prepare('Rename');
  server.holding = true;
  submit();
  await settle(server);
  void auth.recheck();
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(changes).toBe(0);
  server.answerRead();
  await settle(server);
  expect(changes).toBe(1);
  expect(server.faults).toEqual([]);
  await panel.end();
});

test.each(WRITES)('“%s” pressed as the page changes the dataset sends nothing', async (text) => {
  const panel = await prepare(text);
  void toNotes();
  send();
  await settle(server);
  expect(server.writes).toEqual([]);
  expect(server.faults).toEqual([]);
  await panel.end();
});

test('a protection pressed as the page changes the dataset sends nothing', async () => {
  const panel = await open();
  void toNotes();
  press(labelled('Protect')[1]);
  await settle(server);
  expect(server.writes).toEqual([]);
  await panel.end();
});

test.each(WRITES)('“%s” is not sent once it is cancelled', async (text) => {
  const panel = await prepare(text);
  const token = Promise.withResolvers<void>();
  setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
  try {
    send();
    await settle(server);
    (openDialog()
      ? openDialog()!.querySelector<HTMLButtonElement>('[aria-label=Close]')
      : buttons('Cancel')[0]
    )?.click();
    await settle(server);
    token.resolve();
    await settle(server);
    // the form of a new branch has no way to close while it is sent
    expect(server.writes).toHaveLength(text === 'New branch' ? 1 : 0);
  } finally {
    setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
    await panel.end();
  }
});

test.each(['Rename', 'Delete'])(
  '“%s” moves the page only for the caller who pressed it',
  async (text) => {
    for (const next of ['alice', 'bob'] as const) {
      const panel = await prepare(text);
      if (text === 'Delete') {
        // the first press learns of the unmerged commits
        submit();
        await settle(server);
      }
      view.branch = 'dev-wiki';
      await settle(server);
      server.holding = true;
      submit();
      await settle(server);
      server.caller = { name: next, grant: 'server-admin' };
      void auth.recheck();
      await settle(server);
      server.releaseAll();
      await settle(server);
      expect(view.branch, 'while the caller is read').toBe('dev-wiki');
      server.answerRead();
      await settle(server);
      const moved = text === 'Rename' ? 'new-wiki' : 'main';
      expect(view.branch, next).toBe(next === 'alice' ? moved : 'dev-wiki');
      await panel.end();
    }
  },
);
