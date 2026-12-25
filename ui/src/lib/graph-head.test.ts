import { afterEach, expect, it, vi } from 'vitest';
import * as api from './api';
import { freshness, readGraphHead, sharedGraphHead } from './graph-head';

afterEach(() => vi.restoreAllMocks());

const page = (seqs: [number, api.CommitKind][], over: Partial<api.CommitPage> = {}) =>
  ({
    head: seqs[0]?.[0] ?? 0,
    complete: true,
    commits: seqs.map(([seq, kind]) => ({ seq, kind })),
    next: null,
    ...over,
  }) as api.CommitPage;

it('does not count the commits GraphRAG made itself as a change of the graph', async () => {
  vi.spyOn(api, 'commits').mockResolvedValue(
    page([
      [43, 'graphrag'],
      [42, 'graphrag'],
      [41, 'update'],
    ]),
  );
  const g = await readGraphHead('org');
  expect(g).toEqual({ head: 43, changedAt: 41, changedBy: 41 });
  expect(freshness(41, g)).toBe('current');
  expect(freshness(40, g)).toBe('stale');
});

it('pages past a run of GraphRAG commits, up to a bound', async () => {
  const commits = vi
    .spyOn(api, 'commits')
    .mockResolvedValueOnce(page([[9, 'graphrag']], { next: '/x' }))
    .mockResolvedValueOnce(page([[8, 'merge']]));
  expect(await readGraphHead('org')).toEqual({ head: 9, changedAt: 8, changedBy: 8 });
  expect(commits.mock.calls[1][1]).toMatchObject({ before: 9 });

  let seq = 100;
  commits
    .mockReset()
    .mockImplementation(async () => page([[seq--, 'graphrag']], { head: 100, next: '/x' }));
  const g = await readGraphHead('org');
  expect(commits).toHaveBeenCalledTimes(5);
  // nothing after commit 95 changed the data, and what came before was not read
  expect([freshness(95, g), freshness(94, g)]).toEqual(['current', 'unknown']);
});

it('claims nothing when the list lags the log or the commit is not known', async () => {
  vi.spyOn(api, 'commits').mockResolvedValue(page([[4, 'update']], { head: 6, complete: false }));
  const g = await readGraphHead('org');
  expect([4, 3, 6, 7].map((n) => freshness(n, g))).toEqual([
    'unknown',
    'stale',
    'current',
    'unknown', // a commit this history does not have
  ]);
  expect([freshness(null, g), freshness(4, null)]).toEqual(['unknown', 'unknown']);
});

it('shares one read per principal and does not keep a failure', async () => {
  const commits = vi
    .spyOn(api, 'commits')
    .mockRejectedValueOnce(new Error('offline'))
    .mockResolvedValue(page([[1, 'update']]));
  await expect(sharedGraphHead('shared', 'ann')).rejects.toThrow('offline');
  await Promise.all([sharedGraphHead('shared', 'ann'), sharedGraphHead('shared', 'ann')]);
  expect(commits).toHaveBeenCalledTimes(2);
  await sharedGraphHead('shared', 'bob');
  expect(commits).toHaveBeenCalledTimes(3);
  // a commit the page has just seen is not answered from the read before it
  await sharedGraphHead('shared', 'bob', '["id",2]');
  expect(commits).toHaveBeenCalledTimes(4);
});
