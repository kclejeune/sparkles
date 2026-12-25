import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { ConflictError, Dataset, InvalidInputError, factory as f } from '../dist/index.js';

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

test('job workers lease, publish, fail and resolve deliveries', async () => {
  const folder = await mkdtemp(join(tmpdir(), 'sparkles-jobs-'));
  const ds = await Dataset.open(join(folder, 'db'));
  const code = (expected) => (e) => e instanceof ConflictError && e.details.code === expected;
  try {
    await ds.jobs.configure({
      format: 1,
      profile: 2,
      enabled: true,
      definitions: { collect: { kind: 'quads', graphs: ['urn:g'], concurrency: 4 } },
      destinations: {
        sink: {
          channel: 'webhook',
          recipient: 'urn:x-sparkles:principal:recipient',
          definitions: ['collect'],
        },
      },
    });
    assert.equal(await ds.jobs.claim(), null);
    // The payload keeps its own types, whatever its field names are.
    const payload = { limit: '10', commit: 5, version: '7', page: { seq: 1 } };
    const { run } = await ds.jobs.submit('collect', payload, 'one');
    const lease = await ds.jobs.claim(['collect']);
    assert.equal(lease.run, run);
    assert.deepEqual(lease.payload, payload);
    assert.equal(typeof lease.version, 'bigint');
    const renewed = await ds.jobs.renew(run, lease.token, {
      extendMs: 5000,
      expectedVersion: lease.version,
    });
    assert.equal(renewed.version, lease.version + 1n);
    await assert.rejects(
      ds.jobs.renew(run, lease.token, { expectedVersion: lease.version }),
      code('precondition-failed'),
    );
    await assert.rejects(ds.jobs.renew(run, 'wrong'), code('lease-lost'));
    const publication = {
      operation: randomUUID(),
      insert: ['<urn:s> <urn:p> "v" <urn:g> .'],
      checkpoint: 'page=2',
      deliveries: [
        { destination: 'sink', eventType: 'collector.changed', schemaVersion: 1, payload },
      ],
    };
    await assert.rejects(
      ds.jobs.publish(run, lease.token, { ...publication, insert: ['not a quad'] }),
      InvalidInputError,
    );
    const receipt = await ds.jobs.publish(run, lease.token, publication);
    assert.equal(receipt.replayed, false);
    assert.equal(receipt.inserted, 1n);
    const again = await ds.jobs.publish(run, lease.token, publication);
    assert.equal(again.replayed, true);
    assert.equal(again.commit, receipt.commit);
    await assert.rejects(
      ds.jobs.publish(run, lease.token, { operation: publication.operation }),
      code('publication-conflict'),
    );
    assert.equal((await ds.jobs.get(run)).checkpoint, 'page=2');
    const [delivery] = await ds.jobs.deliveries();
    await assert.rejects(ds.jobs.resolveDelivery(delivery.id, { discard: true }), code('conflict'));

    await ds.jobs.submit('collect', {}, 'two');
    const second = await ds.jobs.claim();
    const failed = await ds.jobs.fail(second.run, second.token, {
      reason: 'source unavailable',
      transient: true,
      retryAfterMs: 60_000,
      expectedVersion: second.version,
    });
    assert.equal(failed.state, 'retry-wait');
    await assert.rejects(
      ds.jobs.fail(second.run, second.token, { reason: 'again' }),
      code('lease-lost'),
    );
    assert.deepEqual(await ds.jobs.resume(), { recovery: null, resumed: [] });
    await assert.rejects(ds.jobs.resume([second.run]), code('conflict'));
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
