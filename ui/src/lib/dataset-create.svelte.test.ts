import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { app } from './app.svelte';
import { DatasetCreateRecovery } from './dataset-create.svelte';

const unknown = { kind: 'unknown', message: 'lost' } as const;
let replies: ((names: string[]) => void)[];

beforeEach(() => {
  replies = [];
  vi.stubGlobal('fetch', (url: string) =>
    url === '/api/v1/datasets'
      ? new Promise((resolve) =>
          replies.push((names) =>
            resolve(Response.json({ datasets: names.map((name) => ({ name })) })),
          ),
        )
      : Promise.resolve(Response.json({})),
  );
});
afterEach(() => vi.unstubAllGlobals());

/** Answer the nth refresh, once its request is out. */
async function reply(n: number, names: string[]) {
  await vi.waitFor(() => expect(replies.length).toBeGreaterThan(n));
  replies[n](names);
}

const retire = (recovery: DatasetCreateRecovery) =>
  recovery.retire(
    app.datasets.map((d) => d.name),
    app.datasetsRequest,
  );

it('only a list requested after a guard was recorded retires it', async () => {
  const recovery = new DatasetCreateRecovery();
  recovery.set('a', { kind: 'confirmed' });
  recovery.set('b', unknown);
  const early = app.refreshDatasets();
  recovery.set('a', unknown);
  await reply(0, ['a', 'b']);
  await early;
  retire(recovery);
  expect([...recovery]).toEqual([['a', unknown]]);

  // the same list again, requested since: it does not change `datasets`, and still counts
  const later = app.refreshDatasets();
  await reply(1, ['a', 'b']);
  expect(await later).toBe(false);
  retire(recovery);
  expect(recovery.size).toBe(0);
});

it('a list that lacks the name, or arrives after a newer one, retires nothing', async () => {
  const recovery = new DatasetCreateRecovery();
  const old = app.refreshDatasets();
  recovery.set('a', unknown);
  const next = app.refreshDatasets();
  await reply(1, ['b']);
  await next;
  await reply(0, ['a']);
  await old;
  retire(recovery);
  expect(recovery.get('a')).toBe(unknown);
});
