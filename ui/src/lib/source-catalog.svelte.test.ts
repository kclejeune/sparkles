// The capability probe and what follows from its answers: which records are kept, which reads
// may go out, and that a grant change leaves nothing behind.
import { beforeEach, expect, it, vi } from 'vitest';
import { sourceCatalog } from './source-catalog.svelte';
import { list, readOnly, resource, usage } from './sources-fixture';
import type { Resource, ResourceList } from './sources-api';

type Answer = { status?: number; body: unknown };
let probe: () => Answer | Promise<Answer>;
let usageAnswer: (id: string, signal?: AbortSignal) => Answer | Promise<Answer>;
let asked: string[] = [];

const go = resource('obo-go');
const chebi = resource('obo-chebi');
const show = (resources: Resource[], create?: string[]) => {
  probe = () => ({ body: list(resources, create) satisfies ResourceList });
};
const hide = () => {
  probe = () => ({ status: 404, body: { error: 'no such resource', code: 'no-such-resource' } });
};
const drain = () => vi.waitFor(() => expect(sourceCatalog.usage('obo-go').loading).toBe(false));

beforeEach(() => {
  asked = [];
  sourceCatalog.use(null);
  sourceCatalog.reset();
  usageAnswer = (id) => ({ body: usage(sourceCatalog.find(id)!) });
  vi.stubGlobal('fetch', async (path: string, init?: RequestInit) => {
    asked.push(path);
    const id = /resources\/([^/]+)\/usage/.exec(path)?.[1];
    const { status = 200, body } = await (id
      ? usageAnswer(id, init?.signal ?? undefined)
      : probe());
    init?.signal?.throwIfAborted();
    return new Response(JSON.stringify(body), { status });
  });
});

it('asks nothing about a source of a hidden catalog beyond the probe', async () => {
  hide();
  await sourceCatalog.refresh();
  expect(sourceCatalog.phase).toBe('hidden');
  expect(sourceCatalog.visible).toBe(false);
  sourceCatalog.readUsage(['obo-go']);
  await sourceCatalog.changed();
  expect(new Set(asked)).toEqual(new Set(['/api/v1/server/catalog/resources']));
});

it('shows a visible catalog, and what the caller may change in it', async () => {
  show([readOnly(go)], []);
  expect(await sourceCatalog.refresh()).toBe(true);
  expect(sourceCatalog.visible).toBe(true);
  expect(sourceCatalog.permits(['obo-go'], 'load')).toBe(false);
  expect(() => sourceCatalog.demand(['obo-go'], 'load')).toThrow('Your access');
  const before = sourceCatalog.grants;
  expect(await sourceCatalog.refresh()).toBe(false);
  show([go], ['obo-*']);
  await sourceCatalog.refresh();
  expect(sourceCatalog.permits(['obo-go'], 'load')).toBe(true);
  expect(sourceCatalog.permits(['obo-go', 'obo-chebi'], 'load')).toBe(false);
  expect(sourceCatalog.permits([], 'load')).toBe(false);
  expect(sourceCatalog.grants).not.toBe(before);
  expect(sourceCatalog.admin).toBe(false);
});

it('tells a failed probe from a hidden catalog, and keeps an earlier answer', async () => {
  probe = () => ({ status: 503, body: { error: 'unreadable', code: 'catalog-unreadable' } });
  await sourceCatalog.refresh();
  expect(sourceCatalog.phase).toBe('failed');
  show([go]);
  await sourceCatalog.refresh();
  probe = () => ({ status: 503, body: { error: 'unreadable' } });
  await sourceCatalog.refresh();
  expect(sourceCatalog.visible).toBe(true);
  expect(sourceCatalog.error).toContain('unreadable');
});

it('drops the cached records and the running reads of a revoked source', async () => {
  show([go, chebi]);
  await sourceCatalog.refresh();
  let aborted = false;
  usageAnswer = (id, signal) =>
    id === 'obo-chebi'
      ? new Promise((_, reject) =>
          signal?.addEventListener('abort', () => {
            aborted = true;
            reject(signal.reason);
          }),
        )
      : { body: usage(go) };
  sourceCatalog.readUsage(['obo-go', 'obo-chebi']);
  await drain();
  show([go]);
  await sourceCatalog.refresh();
  expect(aborted).toBe(true);
  expect(sourceCatalog.find('obo-chebi')).toBeUndefined();
  expect(sourceCatalog.usage('obo-chebi').data).toBeNull();
  expect(sourceCatalog.usage('obo-go').data).not.toBeNull();

  hide();
  await sourceCatalog.refresh();
  expect(sourceCatalog.resources).toEqual([]);
  expect(sourceCatalog.access).toBeNull();
  expect(sourceCatalog.usage('obo-go').data).toBeNull();
});

it('checks the grants again when a read finds a source missing', async () => {
  show([go]);
  await sourceCatalog.refresh();
  usageAnswer = () => ({ status: 404, body: { error: 'none', code: 'no-such-resource' } });
  hide();
  sourceCatalog.readUsage(['obo-go']);
  await vi.waitFor(() => expect(sourceCatalog.phase).toBe('hidden'));
});

it('ignores the answer that an earlier caller asked for', async () => {
  const first = Promise.withResolvers<Answer>();
  probe = () => first.promise;
  const old = sourceCatalog.refresh();
  expect(sourceCatalog.use('bob')).toBe(true);
  expect(sourceCatalog.use('bob')).toBe(false);
  first.resolve({ body: list([go]) });
  await old;
  expect(sourceCatalog.phase).toBe('unknown');
  expect(sourceCatalog.resources).toEqual([]);
});

it('reads usage once for each resource and four at a time', async () => {
  const many = Array.from({ length: 9 }, (_, i) => resource(`r${i}`));
  show(many);
  await sourceCatalog.refresh();
  let running = 0;
  let most = 0;
  usageAnswer = async (id) => {
    most = Math.max(most, ++running);
    await new Promise((done) => setTimeout(done));
    running--;
    return { body: usage(sourceCatalog.find(id)!) };
  };
  const ids = many.map((r) => r.id);
  sourceCatalog.readUsage(ids);
  sourceCatalog.readUsage(ids);
  await vi.waitFor(() => expect(sourceCatalog.usages()).toHaveLength(9));
  expect(most).toBe(4);
  expect(asked.filter((p) => p.endsWith('/usage'))).toHaveLength(9);
  sourceCatalog.readUsage(['r0'], true);
  await vi.waitFor(() => expect(asked.filter((p) => p.endsWith('/usage'))).toHaveLength(10));
});

it('knows the usage of sources only once every read succeeded in full', async () => {
  show([go, chebi]);
  await sourceCatalog.refresh();
  const ids = ['obo-go', 'obo-chebi'];
  const settled = () =>
    vi.waitFor(() => expect(ids.some((id) => sourceCatalog.usage(id).loading)).toBe(false));
  expect(sourceCatalog.knows(ids)).toBe(false);
  const held = Promise.withResolvers<Answer>();
  usageAnswer = (id) =>
    id === 'obo-chebi' ? held.promise : { body: usage(sourceCatalog.find(id)!) };
  sourceCatalog.readUsage(ids);
  await drain();
  expect(sourceCatalog.knows(['obo-go'])).toBe(true);
  expect(sourceCatalog.knows(ids)).toBe(false);
  held.resolve({ body: usage(chebi) });
  await settled();
  expect(sourceCatalog.knows(ids)).toBe(true);

  usageAnswer = (id) => ({
    body: { ...usage(sourceCatalog.find(id)!), complete: id !== 'obo-go' },
  });
  sourceCatalog.readUsage(ids, true);
  expect(sourceCatalog.knows(ids)).toBe(false);
  await settled();
  expect(sourceCatalog.knows(ids)).toBe(false);
  // a failure keeps the earlier answer, which may be out of date
  usageAnswer = () => ({ status: 500, body: { error: 'broken' } });
  sourceCatalog.readUsage(['obo-chebi'], true);
  await settled();
  expect(sourceCatalog.usage('obo-chebi').data).not.toBeNull();
  expect(sourceCatalog.knows(['obo-chebi'])).toBe(false);
});
