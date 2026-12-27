import test from 'node:test';
import assert from 'node:assert/strict';
import { access, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import {
  Catalog,
  ConflictError,
  Dataset,
  InvalidInputError,
  UnsupportedError,
  factory as f,
} from '../dist/index.js';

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

/** A source with a leased run, a queued one and a cancelled one. */
async function seedJobs(ds) {
  await ds.jobs.configure({
    format: 1,
    profile: 1,
    enabled: true,
    definitions: { collect: { kind: 'quads', graphs: ['urn:g'], concurrency: 4 } },
  });
  const runs = [];
  for (const key of ['leased', 'queued', 'cancelled'])
    runs.push((await ds.jobs.submit('collect', { key }, key)).run);
  assert.equal((await ds.jobs.claim()).run, runs[0]);
  await ds.jobs.cancel(runs[2]);
  return runs;
}
const clonedCounts = { runs: 3, paused: 2, deliveries: 0, schedules: 0, skipped: 0 };
async function assertCopied(ds, runs) {
  const copied = (await ds.jobs.list()).runs;
  assert.deepEqual(copied.map((r) => r.state).sort(), ['cancelled', 'paused', 'paused']);
  assert(copied.every((r) => !runs.includes(r.id)));
  // Unfinished work waits for an administrator.
  assert.equal(await ds.jobs.claim(), null);
  const { run } = await ds.jobs.submit('collect', { key: 'queued' }, 'queued');
  await ds.jobs.resume([run]);
  assert.equal((await ds.jobs.claim()).run, run);
}

test('clones copy the job records only on request', async () => {
  const folder = await mkdtemp(join(tmpdir(), 'sparkles-clone-jobs-'));
  const open = [];
  const own = (ds) => (open.push(ds), ds);
  try {
    const ds = own(await Dataset.open(join(folder, 'db')));
    const runs = await seedJobs(ds);
    assert.equal(ds.clonedJobs, null);

    assert.equal(await ds.cloneTo(join(folder, 'plain')), null);
    assert.equal(await ds.cloneTo(join(folder, 'explicit'), { jobs: false }), null);
    for (const name of ['plain', 'explicit'])
      assert.deepEqual((await own(await Dataset.open(join(folder, name))).jobs.list()).runs, []);
    for (const options of [undefined, { jobs: false }]) {
      const plain = own(await ds.cloneToMemory('plain', options));
      assert.equal(plain.clonedJobs, null);
      assert.deepEqual((await plain.jobs.list()).runs, []);
    }

    assert.deepEqual(await ds.cloneTo(join(folder, 'copy'), { jobs: true }), clonedCounts);
    await assertCopied(own(await Dataset.open(join(folder, 'copy'))), runs);
    const memory = own(await ds.cloneToMemory('memory', { jobs: true }));
    assert.deepEqual(memory.clonedJobs, clonedCounts);
    await assertCopied(memory, runs);

    // The records belong to every graph of the head, and the source keeps its own work.
    const refused = join(folder, 'refused');
    await assert.rejects(ds.cloneTo(refused, { jobs: 'copy' }), InvalidInputError);
    await assert.rejects(ds.cloneToMemory('bad', { jobs: 'copy' }), InvalidInputError);
    for (const options of [false, [], 0, 'jobs', null]) {
      await assert.rejects(ds.cloneTo(refused, options), InvalidInputError);
      await assert.rejects(ds.cloneToMemory('bad', options), InvalidInputError);
    }
    await assert.rejects(ds.cloneTo(refused, { graphs: ['urn:g'] }), UnsupportedError);
    await assert.rejects(
      ds.cloneToMemory('bad', { jobs: true, graphs: ['default'] }),
      InvalidInputError,
    );
    await ds.branches.create('topic');
    const topic = own(await ds.branch('topic'));
    await assert.rejects(topic.cloneTo(refused, { jobs: true }), InvalidInputError);
    await assert.rejects(access(refused));
    assert.equal((await ds.jobs.get(runs[0])).state, 'leased');
    assert.equal((await ds.jobs.get(runs[1])).state, 'queued');
  } finally {
    for (const ds of open.reverse()) await ds.close();
    await rm(folder, { recursive: true, force: true });
  }
});

test('catalog clones copy the job records only on request', async () => {
  const folder = await mkdtemp(join(tmpdir(), 'sparkles-catalog-jobs-'));
  const cat = await Catalog.open(folder);
  try {
    const runs = await seedJobs(await cat.create('source'));
    const plain = await cat.clone('source', 'plain');
    assert.equal(plain.clonedJobs, null);
    assert.deepEqual((await plain.jobs.list()).runs, []);
    const copy = await cat.clone('source', 'copy', { jobs: true });
    assert.deepEqual(copy.clonedJobs, clonedCounts);
    await assertCopied(copy, runs);
    assert.equal((await cat.get('copy')).clonedJobs, null);
    await assert.rejects(cat.clone('source', 'bad', { jobs: 'copy' }), InvalidInputError);
    for (const selection of [{ graphs: ['urn:g'] }, { inferences: 'drop' }, { at: 1 }, { x: 1 }])
      await assert.rejects(
        cat.clone('source', 'bad', { jobs: true, ...selection }),
        UnsupportedError,
      );
    for (const options of [false, [], null])
      await assert.rejects(cat.clone('source', 'bad', options), InvalidInputError);
    assert.equal(await cat.get('bad'), null);

    // A change to the caller's object after the call reaches neither the choice nor the rest.
    const optedOut = { jobs: false };
    const without = cat.clone('source', 'without', optedOut);
    Object.assign(optedOut, { jobs: true, timeout: 0, signal: AbortSignal.abort() });
    assert.equal((await without).clonedJobs, null);
    assert.deepEqual((await (await without).jobs.list()).runs, []);
    const optedIn = { jobs: true };
    const withJobs = cat.clone('source', 'with', optedIn);
    optedIn.jobs = false;
    assert.deepEqual((await withJobs).clonedJobs, clonedCounts);
  } finally {
    await cat.close();
    await rm(folder, { recursive: true, force: true });
  }
});
