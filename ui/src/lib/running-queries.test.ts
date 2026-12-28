import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import RunningQueryProgress from './components/RunningQueryProgress.svelte';
import {
  followedId,
  followQuery,
  listRunning,
  memoryUsage,
  queryFollowers,
  timeUsage,
  usage,
  type RunningQuery,
} from './running-queries';

afterEach(() => vi.unstubAllGlobals());

const old: RunningQuery = {
  id: 'q-1',
  registration: 'r',
  principal: 'user:bob',
  branch: 'main',
  elapsedMs: 15_000,
  state: 'running',
};
const query: RunningQuery = {
  ...old,
  phase: 'sorting',
  rowsEmitted: 1200,
  memoryBytes: 512 * 1024 ** 2,
  memoryLimitBytes: 1024 ** 3,
  timeoutMs: 60_000,
};
const text = (q: RunningQuery) =>
  render(RunningQueryProgress, { props: { query: q } }).body.replace(/<!--.*?-->/g, '');

describe('usage', () => {
  it('compares memory and time with their limits', () => {
    expect(memoryUsage(query)).toEqual({ text: '512 MiB / 1.0 GiB', ratio: 0.5 });
    expect(timeUsage(query)).toEqual({ text: '15.0 s / 60.0 s', ratio: 0.25 });
  });
  it('draws no ratio without a limit and no figure without a value', () => {
    expect(timeUsage(old)).toEqual({ text: '15.0 s' });
    expect(memoryUsage(old)).toBeUndefined();
    expect(usage(0, 10, String)).toEqual({ text: '0 / 10', ratio: 0 });
  });
  it('stops at the limit, which the time since the request can pass', () => {
    expect(timeUsage({ ...query, elapsedMs: 61_000 })?.ratio).toBe(1);
  });
});

describe('RunningQueryProgress', () => {
  it('shows the phase, rows, memory and time', () => {
    const body = text(query);
    for (const part of ['sorting', '1,200 rows', '512 MiB / 1.0 GiB', '15.0 s / 60.0 s'])
      expect(body).toContain(part);
    expect(body.match(/<progress/g)).toHaveLength(2);
    expect(body).toContain('aria-label="Memory of the limit"');
  });
  it('shows only the elapsed time for a server without live progress', () => {
    const body = text(old);
    expect(body).toContain('15.0 s');
    expect(body).not.toMatch(/<progress|badge|rows|undefined|NaN/);
  });
});

describe('requests', () => {
  it('filters by dataset and never by query text', async () => {
    const fetch = vi.fn(async (_url: string, _init?: RequestInit) => Response.json([query]));
    vi.stubGlobal('fetch', fetch);
    await expect(listRunning('a b')).resolves.toEqual([query]);
    expect(String(fetch.mock.calls[0][0])).toMatch(/\/api\/v1\/server\/queries\?dataset=a%20b$/);
  });
});

describe('followQuery', () => {
  let listed: RunningQuery[];
  beforeEach(() => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => Response.json(listed)),
    );
  });
  const alice = { ...query, principal: 'user:alice', registration: 's' };

  it('finds one query on its branch, and none once it has ended', async () => {
    const other = { ...query, branch: 'draft', registration: 's' };
    listed = [query, other];
    const follow = followQuery('wiki', 'q-1');
    await expect(follow()).resolves.toEqual(query);
    await expect(followQuery('wiki@draft', 'q-1')()).resolves.toEqual(other);
    await expect(followQuery('wiki', 'q-2')()).resolves.toBeUndefined();
    listed = [other];
    await expect(follow()).resolves.toBeUndefined();
  });
  it.each([
    ['the other query', query],
    ["the caller's query", alice],
  ])('shows none of several queries that share the id once %s ends first', async (_, left) => {
    listed = [alice, query];
    const follow = followQuery('wiki', 'q-1');
    await expect(follow()).resolves.toBeUndefined();
    listed = [left];
    await expect(follow()).resolves.toBeUndefined();
    listed = [];
    await expect(follow()).resolves.toBeUndefined();
    listed = [left];
    await expect(follow()).resolves.toBeUndefined();
  });
  it('resolves an ambiguous id with the one that the server assigned', async () => {
    const assigned = { ...query, id: 'assigned' };
    listed = [alice, { ...alice, principal: 'user:carol', registration: 't' }, assigned];
    await expect(followQuery('wiki', followedId(undefined, 'q-1')!)()).resolves.toBeUndefined();
    await expect(followQuery('wiki', followedId('assigned', 'q-1')!)()).resolves.toEqual(assigned);
  });
  it('keeps to the execution it identified', async () => {
    listed = [query];
    const follow = followQuery('wiki', 'q-1');
    await expect(follow()).resolves.toEqual(query);
    const later = { ...query, rowsEmitted: 2400 };
    listed = [alice, later];
    await expect(follow()).resolves.toEqual(later);
    listed = [alice];
    await expect(follow()).resolves.toBeUndefined();
  });
  it('finds a query under the id that the server gave it', async () => {
    // Alice's query holds the requested id, so the server assigned another to this one.
    const reassigned = { ...query, id: 'assigned' };
    listed = [alice, reassigned];
    await expect(followQuery('wiki', followedId('assigned', 'q-1')!)()).resolves.toEqual(
      reassigned,
    );
    expect(followedId(undefined, 'q-1')).toBe('q-1');
    expect(followedId(undefined, undefined)).toBeUndefined();
  });
});

describe('queryFollowers', () => {
  const alice = { ...query, principal: 'user:alice', registration: 's' };
  let listed: RunningQuery[];
  beforeEach(() => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => Response.json(listed)),
    );
  });

  // Each call stands for the page showing the tab of that execution.
  it('keeps an ambiguous execution unresolved across a tab switch', async () => {
    const show = queryFollowers();
    const [run, otherTab] = [new AbortController(), new AbortController()];
    listed = [alice, query];
    await expect(show(run, 'wiki', 'q-1')()).resolves.toBeUndefined();
    // The caller's query ends while another tab is shown, and its comparison runs on.
    const other = { ...query, id: 'q-2', registration: 'o' };
    listed = [alice, other];
    await expect(show(otherTab, 'wiki', 'q-2')()).resolves.toEqual(other);
    await expect(show(run, 'wiki', 'q-1')()).resolves.toBeUndefined();
  });
  it('keeps the registration across a tab switch', async () => {
    const show = queryFollowers();
    const [run, otherTab] = [new AbortController(), new AbortController()];
    listed = [query];
    await expect(show(run, 'wiki', 'q-1')()).resolves.toEqual(query);
    await show(otherTab, 'wiki', 'q-2')();
    listed = [alice, query];
    await expect(show(run, 'wiki', 'q-1')()).resolves.toEqual(query);
    listed = [alice];
    await expect(show(run, 'wiki', 'q-1')()).resolves.toBeUndefined();
  });
  it('starts over for a new run and for the id that the server assigned', async () => {
    const show = queryFollowers();
    const run = new AbortController();
    const assigned = { ...query, id: 'assigned' };
    listed = [alice, query, assigned];
    await expect(show(run, 'wiki', 'q-1')()).resolves.toBeUndefined();
    await expect(show(run, 'wiki', 'assigned')()).resolves.toEqual(assigned);
    listed = [query];
    await expect(show(new AbortController(), 'wiki', 'q-1')()).resolves.toEqual(query);
  });
});
