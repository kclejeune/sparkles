// The merge page's Merge button when the caller, the branches or the page change under it.
import { mount, unmount } from 'svelte';
import { afterAll, beforeAll, beforeEach, expect, test, vi } from 'vitest';
import { setAuthHooks } from './api';
import { toasts } from './app.svelte';
import { auth } from './auth.svelte';
import { may, reply, settle, signIn, SimServer, type, type Grant, type Request } from './auth-sim';
import MergePage from '../routes/datasets/[name]/merge/+page.svelte';

const compare = (source: string) =>
  new URL(`http://localhost/ui/datasets/wiki/merge?source=${source}&target=main`);
const location = $state({ url: compare('dev') });
const visited: string[] = [];
vi.mock('$app/navigation', () => ({ goto: (to: string) => void visited.push(to) }));
vi.mock('$app/state', () => ({
  page: {
    params: { name: 'wiki' },
    get url() {
      return location.url;
    },
  },
}));

class MergeServer extends SimServer {
  merges: string[] = [];
  previews = 0;

  constructor() {
    super(['wiki']);
  }

  protected answer({ path, url, body }: Request): Response {
    const sent = body as {
      source: string;
      target: string;
      dryRun?: boolean;
      limit?: number;
    } | null;
    const source = sent?.source ?? url.searchParams.get('source');
    const outcome = {
      source: { branch: source, seq: 3 },
      target: { branch: sent?.target ?? url.searchParams.get('target'), seq: 2 },
      base: { branch: 'main', seq: 1 },
      changes: { inserted: 1, deleted: 0 },
      conflictCount: 0,
    };
    if (path === '/api/v1/server') return reply({ readOnly: false });
    if (path.endsWith('/branches')) return reply({ branches: [] });
    if (path !== '/api/v1/datasets/wiki/merge') return reply({ error: 'not here' }, 404);
    if (!may(this.confirmed, 'read')) return reply({ error: 'refused' }, 403);
    if (sent?.dryRun) {
      if (sent.limit != null) this.previews++;
      const changes = { total: 0, limit: 500, truncated: false, quads: [] };
      return reply({
        dryRun: true,
        wouldCommit: true,
        outcome: 'commit',
        head: 2,
        changes,
        merge: outcome,
      });
    }
    this.merges.push(`${source} for ${this.confirmed?.name}`);
    if (
      !may(
        { ...this.caller, grant: this.branches[sent?.target ?? ''] ?? this.caller.grant },
        'write',
      )
    )
      this.faults.push('a merge without write access');
    return reply(outcome);
  }
}

let server = new MergeServer();
beforeAll(async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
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

const mergeButton = () =>
  [...document.querySelectorAll<HTMLButtonElement>('button.primary')].find((b) =>
    b.textContent?.includes('Merge'),
  );
/** The dry run follows a moment after the comparison. */
async function reviewed() {
  await settle(server);
  vi.advanceTimersByTime(300);
  await settle(server);
}
async function open() {
  server = new MergeServer();
  toasts.items = [];
  visited.length = 0;
  location.url = compare('dev');
  await signIn(server);
  const component = mount(MergePage, { target: document.body });
  await reviewed();
  expect(mergeButton()?.disabled).toBe(false);
  let mounted = true;
  return async () => {
    if (mounted) await unmount(component);
    mounted = false;
  };
}

const takeOver = async (grant: Grant, name: 'alice' | 'bob') => {
  server.caller = { name, grant };
  void auth.recheck();
  await settle(server);
  server.answerRead();
};
const ENDINGS: [string, (close: () => Promise<void>) => Promise<void>][] = [
  ['another caller', () => takeOver('write', 'bob')],
  ['a new read of the caller', async () => void auth.recheck()],
  ['a lost grant', () => takeOver('read', 'alice')],
  ['another comparison', async () => void (location.url = compare('other'))],
  ['the page closing', (close) => close()],
];

test.each(ENDINGS)('%s stops a merge before it is sent', async (_, end) => {
  const close = await open();
  const token = Promise.withResolvers<void>();
  setAuthHooks({ csrf: () => undefined, ready: () => token.promise });
  try {
    mergeButton()?.click();
    await settle(server);
    await end(close);
    await settle(server);
    token.resolve();
    await settle(server);
    expect(server.merges).toEqual([]);
    expect(visited).toEqual([]);
  } finally {
    setAuthHooks({ csrf: () => auth.who?.csrfToken, ready: () => auth.ensure() });
    await close();
  }
});

test.each([ENDINGS[3], ENDINGS[4]])('%s keeps a late merge from navigating', async (_, end) => {
  const close = await open();
  server.holding = true;
  mergeButton()?.click();
  await settle(server);
  expect(server.merges).toEqual(['dev for alice']);
  await end(close);
  await settle(server);
  server.releaseAll();
  await settle(server);
  expect(visited).toEqual([]);
  expect(toasts.items.map((t) => t.text)).toEqual(['Merged dev into main']);
  await close();
});

test('a merge message does not pass to another caller', async () => {
  const close = await open();
  const message = () => document.querySelector<HTMLInputElement>('.message input')!;
  type(message(), 'from alice');
  await takeOver('write', 'alice');
  await reviewed();
  expect(message().value).toBe('from alice');
  await takeOver('write', 'bob');
  await reviewed();
  expect(message().value).toBe('');
  mergeButton()?.click();
  await settle(server);
  expect(server.merges).toEqual(['dev for bob']);
  expect(server.faults).toEqual([]);
  expect(visited).toHaveLength(1);
  await close();
});

test.each(['alice', 'bob'] as const)(
  'a merge answered while the caller is read opens the branch for the caller who merged, with %s confirmed',
  async (next) => {
    const close = await open();
    server.holding = true;
    mergeButton()?.click();
    await settle(server);
    server.caller = { name: next, grant: 'write' };
    void auth.recheck();
    await settle(server);
    server.releaseAll();
    await settle(server);
    expect(visited).toEqual([]);
    server.answerRead();
    await settle(server);
    expect(visited).toEqual(next === 'alice' ? ['/ui/datasets/wiki'] : []);
    await close();
  },
);

test('a merge pressed as the page changes the comparison sends nothing', async () => {
  const close = await open();
  location.url = compare('other');
  mergeButton()?.click();
  await settle(server);
  expect(server.merges).toEqual([]);
  await close();
});

test('a comparison goes with the access to read it, and its choices with it', async () => {
  const close = await open();
  const shown = () => document.body.textContent?.includes('dev@3') ?? false;
  const message = () => document.querySelector<HTMLInputElement>('.message input');
  type(message(), 'from alice');
  expect(shown()).toBe(true);
  // the answers wait, so that only the change of the grants can clear the page
  server.holding = true;
  await takeOver('none', 'alice');
  await settle(server);
  expect(shown()).toBe(false);
  expect(mergeButton()).toBeUndefined();
  server.releaseAll();
  await settle(server);
  expect(document.body.textContent).toContain('Could not compare dev with main.');
  await takeOver('write', 'alice');
  await reviewed();
  expect(shown()).toBe(true);
  expect(message()?.value).toBe('');
  await close();
});

test('a comparison is read again for other grants, and not for the same ones', async () => {
  const close = await open();
  expect(server.previews).toBe(1);
  await takeOver('write', 'alice');
  await reviewed();
  // the first caller administers the server
  const { previews } = server;
  expect(previews).toBeGreaterThan(1);
  type(document.querySelector<HTMLInputElement>('.message input'), 'from alice');
  await takeOver('write', 'alice');
  await reviewed();
  expect(server.previews).toBe(previews);
  await takeOver('admin', 'alice');
  await reviewed();
  expect(server.previews).toBeGreaterThan(previews);
  expect(document.querySelector<HTMLInputElement>('.message input')?.value).toBe('from alice');
  await close();
});

// main keeps its grant in each of these, so only the answer for the branch tells the change
test.each([
  ['the source can no longer be read', 'dev', 'dev', 'main', 'none'],
  ['the target can no longer be written', 'live', 'dev', 'live', 'read'],
] as const)('a comparison goes once %s', async (_, branch, source, target, grant) => {
  const close = await open();
  const shown = () => document.body.textContent?.includes(`${source}@3`) ?? false;
  await takeOver('write', 'alice');
  location.url = new URL(
    `http://localhost/ui/datasets/wiki/merge?source=${source}&target=${target}`,
  );
  await reviewed();
  expect(shown()).toBe(true);
  expect(mergeButton()?.disabled).toBe(false);
  server.branches = { [branch]: grant };
  server.holding = true;
  await takeOver('write', 'alice');
  await settle(server);
  // the caller is confirmed, and what they may do on the branch is not
  expect(mergeButton()?.disabled).toBe(true);
  mergeButton()?.click();
  await settle(server);
  while (server.waiting.some((w) => w.path === '/api/v1/auth/me')) {
    server.release(server.waiting.length - 1);
    await settle(server);
  }
  expect(shown()).toBe(false);
  expect(mergeButton()).toBeUndefined();
  server.releaseAll();
  await reviewed();
  expect(mergeButton()?.disabled ?? true).toBe(true);
  expect(server.merges).toEqual([]);
  await close();
});

test('a merge needs write access to its target, and not to main', async () => {
  const close = await open();
  await takeOver('read', 'alice');
  server.branches = { live: 'write' };
  location.url = new URL('http://localhost/ui/datasets/wiki/merge?source=dev&target=live');
  await reviewed();
  expect(mergeButton()?.disabled).toBe(false);
  mergeButton()?.click();
  await settle(server);
  expect(server.merges).toEqual(['dev for alice']);
  await close();
});

test('grants on a branch that stay refused are not asked for in a loop', async () => {
  const close = await open();
  /** Answer every read of the caller, which each refusal asks for, as the same caller. */
  const confirm = async (times: number) => {
    for (let i = 0; i < times; i++) {
      server.answerRead();
      await settle(server);
    }
  };
  server.refusesBranches = true;
  await takeOver('server-admin', 'alice');
  const before = server.branchReads;
  await settle(server);
  await confirm(8);
  expect(server.branchReads - before, 'while the clock stands still').toBeLessThanOrEqual(2);
  expect(mergeButton()?.disabled ?? true).toBe(true);
  for (let i = 0; i < 60; i++) {
    vi.advanceTimersByTime(1000);
    await settle(server);
    await confirm(1);
  }
  const refused = server.branchReads - before;
  expect(refused, 'in a minute').toBeGreaterThan(2);
  expect(refused, 'in a minute').toBeLessThanOrEqual(10);
  // the page goes on by itself once the server answers again
  server.refusesBranches = false;
  for (let i = 0; i < 70; i++) {
    vi.advanceTimersByTime(1000);
    await settle(server);
    await confirm(1);
  }
  await reviewed();
  expect(mergeButton()?.disabled).toBe(false);
  await close();
});
