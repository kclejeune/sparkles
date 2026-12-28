import { afterEach, expect, it, vi } from 'vitest';
import { createView, listViews, retryKey } from './dataset-operations';

afterEach(() => vi.unstubAllGlobals());

const signal = new AbortController().signal;
const root = '/api/v1/datasets/people/views';
const query = 'SELECT * WHERE { ?s ?p ?o }';

it('refuses to replace a view even when the initial list failed or was stale', async () => {
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(Response.json({ error: 'Unavailable' }, { status: 503 }))
    .mockResolvedValueOnce(Response.json({ name: 'names' }));
  vi.stubGlobal('fetch', fetch);
  await expect(listViews(root, signal)).rejects.toThrow();
  await expect(createView(root, 'names', query, signal)).rejects.toThrow(/already exists/);
  expect(fetch).toHaveBeenLastCalledWith(
    root + '/names',
    expect.objectContaining({ cache: 'no-store' }),
  );
  expect(fetch.mock.calls.some(([, init]) => init.method === 'PUT')).toBe(false);
});

it.each([403, 404, 503])('does not create after an ambiguous lookup (%i)', async (status) => {
  const fetch = vi.fn().mockResolvedValueOnce(Response.json({ error: 'Unknown' }, { status }));
  vi.stubGlobal('fetch', fetch);
  await expect(createView(root, 'names', query, signal)).rejects.toThrow();
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('creates only after an explicit missing-view response', async () => {
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(
      Response.json({ error: 'Missing', code: 'view-not-found' }, { status: 404 }),
    )
    .mockResolvedValueOnce(Response.json({ name: 'names' }));
  vi.stubGlobal('fetch', fetch);
  await expect(createView(root, 'names', query, signal)).resolves.toMatchObject({ name: 'names' });
  expect(fetch).toHaveBeenLastCalledWith(
    root + '/names',
    expect.objectContaining({ method: 'PUT', body: JSON.stringify({ query }) }),
  );
});

it('reuses the failed run retry key after a reload loses the response', async () => {
  const key = retryKey('job-1');
  vi.resetModules();
  const fresh = await import('./dataset-operations');
  expect(fresh.retryKey('job-1')).toBe(key);
  expect(fresh.retryKey('job-2')).not.toBe(key);
});
