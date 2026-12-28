import { describe, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import { datasetMissing, DatasetRead, readFailure } from './read-state.svelte';

const STALE = 1000;

describe('readFailure', () => {
  it.each([
    [new ApiError(401, 'sign in'), 'unauthorized'],
    [new ApiError(403, 'forbidden'), 'unauthorized'],
    [new ApiError(404, '404 Not Found'), 'unsupported'],
    [new ApiError(405, 'method not allowed'), 'unsupported'],
    [new ApiError(501, 'not implemented'), 'unsupported'],
    [new ApiError(404, 'no such dataset: /org'), 'unavailable'],
    [new ApiError(503, 'dataset /org is opening; retry later'), 'unavailable'],
    [new ApiError(0, 'Cannot reach the Sparkles server'), 'unavailable'],
    [new Error('unknown role'), 'unavailable'],
  ])('%s is %s', (e, kind) => expect(readFailure(e, 'org')).toBe(kind));

  it('reads a missing `$` dataset as a missing route', () => {
    // an older server routes `/api/v1/datasets/org/replication` to the graph store of a dataset `$`
    const e = new ApiError(404, 'no such dataset: /$');
    expect(datasetMissing(e, 'org')).toBe(false);
    expect(readFailure(e, 'org')).toBe('unsupported');
  });
});

describe('DatasetRead', () => {
  it('goes from loading to ready, and to stale with age', async () => {
    const r = new DatasetRead(async () => 1, STALE);
    expect(r.phase(Date.now())).toBe('loading');
    await expect(r.load('org')).resolves.toBe(1);
    expect(r.phase(r.at)).toBe('ready');
    expect(r.phase(r.at + STALE)).toBe('ready');
    expect(r.phase(r.at + STALE + 1)).toBe('stale');
  });

  it('keeps the earlier answer after a failure, as stale, and recovers', async () => {
    const read = vi
      .fn<() => Promise<number>>()
      .mockResolvedValueOnce(1)
      .mockRejectedValueOnce(new ApiError(500, 'offline'))
      .mockResolvedValueOnce(2);
    const r = new DatasetRead(read, STALE);
    await r.load('org');
    await expect(r.load('org')).resolves.toBeNull();
    expect([r.data, r.phase(r.at)]).toEqual([1, 'stale']);
    await r.load('org');
    expect([r.data, r.error, r.phase(r.at)]).toEqual([2, null, 'ready']);
  });

  it('is unavailable, not empty, when the first read fails', async () => {
    const r = new DatasetRead(async () => Promise.reject(new ApiError(500, 'offline')), STALE);
    await r.load('org');
    expect([r.data, r.loading, r.phase(Date.now())]).toEqual([null, false, 'unavailable']);
  });

  it.each([
    [new ApiError(403, 'forbidden'), 'unauthorized'],
    [new ApiError(404, 'not found'), 'unsupported'],
    [new ApiError(404, 'no such dataset: /org'), 'unavailable'],
  ])('drops the earlier answer after %s', async (e, phase) => {
    const read = vi.fn<() => Promise<number>>().mockResolvedValueOnce(1).mockRejectedValueOnce(e);
    const r = new DatasetRead(read, STALE);
    await r.load('org');
    await r.load('org');
    expect([r.data, r.phase(Date.now())]).toEqual([null, phase]);
  });

  /** A read whose answers the test gives in its own order. */
  function held() {
    const asked: (PromiseWithResolvers<string> & { signal?: AbortSignal })[] = [];
    const r = new DatasetRead((_ds: string, signal?: AbortSignal) => {
      const d = { ...Promise.withResolvers<string>(), signal };
      asked.push(d);
      return d.promise;
    }, STALE);
    return { r, asked };
  }

  it('aborts and ignores a read that a newer one superseded', async () => {
    const { r, asked } = held();
    const first = r.load('org');
    const second = r.load('org');
    expect(asked[0].signal?.aborted).toBe(true);
    asked[1].resolve('new');
    await second;
    asked[0].resolve('old');
    await expect(first).resolves.toBeNull();
    expect([r.data, r.loading]).toEqual(['new', false]);
  });

  it('ignores a late failure, and stays loading for the newer read', async () => {
    const { r, asked } = held();
    const first = r.load('org');
    const second = r.load('org');
    asked[0].reject(new ApiError(403, 'forbidden'));
    await first;
    expect([r.error, r.loading, r.phase(Date.now())]).toEqual([null, true, 'loading']);
    asked[1].resolve('new');
    await second;
    expect(r.phase(r.at)).toBe('ready');
  });

  it('clears the state at once for another dataset', async () => {
    const { r, asked } = held();
    const first = r.load('a');
    asked[0].resolve('of a');
    await first;
    const late = r.load('a');
    const other = r.load('b');
    expect([r.ds, r.data, r.phase(Date.now())]).toEqual(['b', null, 'loading']);
    asked[1].resolve('late of a');
    await late;
    expect(r.data).toBeNull();
    asked[2].resolve('of b');
    await other;
    expect(r.data).toBe('of b');
  });

  it('is stale from an invalidation until the next answer, and drops a read before it', async () => {
    const { r, asked } = held();
    const first = r.load('org');
    asked[0].resolve('primary');
    await first;
    const before = r.load('org');
    r.invalidate();
    expect([r.data, r.loading, r.phase(r.at)]).toEqual(['primary', false, 'stale']);
    asked[1].resolve('primary, read before the change');
    await before;
    expect(r.phase(r.at)).toBe('stale');
    const after = r.load('org');
    asked[2].resolve('demoted');
    await after;
    expect([r.data, r.phase(r.at)]).toEqual(['demoted', 'ready']);
  });

  it('gives up its read when stopped', async () => {
    const { r, asked } = held();
    const first = r.load('org');
    r.stop();
    expect([asked[0].signal?.aborted, r.loading]).toEqual([true, false]);
    asked[0].resolve('late');
    await first;
    expect(r.data).toBeNull();
  });
});
