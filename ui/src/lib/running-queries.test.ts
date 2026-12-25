import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import RunningQueryProgress from './components/RunningQueryProgress.svelte';
import {
  listRunning,
  memoryUsage,
  runningQuery,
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
    expect(String(fetch.mock.calls[0][0])).toMatch(/\/\$\/running\?dataset=a%20b$/);
  });
  it('finds one query on its branch, and none once it has ended', async () => {
    const other = { ...query, branch: 'draft', registration: 's' };
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => Response.json([query, other])),
    );
    await expect(runningQuery('wiki', 'q-1')).resolves.toEqual(query);
    await expect(runningQuery('wiki@draft', 'q-1')).resolves.toEqual(other);
    await expect(runningQuery('wiki', 'q-2')).resolves.toBeUndefined();
  });
});
