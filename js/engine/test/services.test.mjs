import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Dataset, factory as f } from '../dist/index.js';

test('views preserve counts and closing wakes a pending live read', async () => {
  const ds = Dataset.memory();
  const query = 'SELECT ?s WHERE { ?s <urn:p> ?o }';
  try {
    const quad = (s, o) => f.quad(f.namedNode(s), f.namedNode('urn:p'), f.literal(o));
    const a = quad('urn:a', '1'),
      b = quad('urn:a', '2'),
      missing = quad('urn:b', '2');
    await ds.addAll([a, b]);
    assert.deepEqual(await ds.hasAll([b, missing, a, missing, b]), [
      true,
      false,
      true,
      false,
      true,
    ]);
    await ds.views.put('people', query);
    await ds.views.waitBuilt('people', 5000);
    assert.equal((await ds.views.list()).length, 1);
    assert.equal((await ds.views.read('people')).rows[0].count, 2);
    assert.equal(await ds.views.delete('people'), true);
    assert.equal(await ds.views.get('people'), null);
    const live = ds.live(query);
    assert.equal((await live.next()).value.event, 'snapshot');
    const pending = live.next();
    await live.return();
    assert.equal((await pending).done, true);
    const controller = new AbortController();
    const cancellable = ds.live(query, { signal: controller.signal });
    await cancellable.next();
    const aborted = assert.rejects(cancellable.next(), { name: 'AbortError' });
    controller.abort();
    await aborted;
  } finally {
    await ds.close();
  }
});

test('durable jobs, gate settings and explicit named updates', async () => {
  const folder = await mkdtemp(join(tmpdir(), 'sparkles-services-'));
  const ds = await Dataset.open(join(folder, 'db'));
  try {
    await ds.jobs.configure({
      format: 1,
      profile: 1,
      enabled: true,
      definitions: { collect: { kind: 'quads', graphs: ['urn:g'] } },
    });
    const { run } = await ds.jobs.submit('collect', { secret: 'hidden' }, 'key');
    assert.equal((await ds.jobs.list()).runs.length, 1);
    assert.equal((await ds.jobs.get(run)).payload, undefined);
    await ds.jobs.cancel(run);
    assert.deepEqual(await ds.jobs.deliveries(), []);
    assert.deepEqual(await ds.gate.set('main', []), []);
    assert.deepEqual((await ds.gate.runs('main')).runs, []);
    await ds.queries.put('add', { kind: 'update', query: 'INSERT DATA { <urn:a> <urn:p> 1 }' });
    assert.equal(Number((await ds.queries.update('add')).inserted), 1);
  } finally {
    await ds.close();
    await rm(folder, { recursive: true, force: true });
  }
});

test('closed and aborted live iterators release admission before garbage collection', async () => {
  const ds = Dataset.memory();
  const retained = [];
  try {
    // Keep more than the default 1,000 live handles reachable throughout the test.
    for (let i = 0; i <= 1000; ++i) {
      const controller = new AbortController();
      const live = ds.live('SELECT ?s WHERE { ?s <urn:p> ?o }', { signal: controller.signal });
      retained.push(live);
      assert.equal((await live.next()).value.event, 'snapshot');
      if (i % 2) controller.abort();
      else await live.return();
    }
    assert.equal(retained.length, 1001);
  } finally {
    await ds.close();
  }
});
