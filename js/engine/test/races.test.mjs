// Calls that a close, an abort or the end of a transaction overtakes while they run. The
// addon is a stand-in in JavaScript, whose answers take a few promise steps, so each test
// tries every step at which the other event can come.

import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const addon = fileURLToPath(new URL('./fixtures/memory-addon.cjs', import.meta.url));
process.env.SPARKLES_NODE_NATIVE = addon;
const { control } = createRequire(import.meta.url)(addon);
const { Catalog, Dataset, Repository, factory } = await import('../dist/index.js');

const integer = factory.namedNode('http://www.w3.org/2001/XMLSchema#integer');
const quad = (n) =>
  factory.quad(
    factory.namedNode('urn:s'),
    factory.namedNode('urn:p'),
    factory.literal(`${n}`, integer),
  );
const UPDATE = 'INSERT DATA { <urn:s> <urn:p> 1 }';
const SELECT = 'SELECT * { ?s ?p ?o }';
const turn = () => new Promise((resolve) => setImmediate(resolve));
const timers = () => process.getActiveResourcesInfo().filter((kind) => kind === 'Timeout').length;
const steps = async (n) => {
  for (let i = 0; i < n; i++) await null;
};
/** Run a trial for each step at which an event can overtake a call. */
async function atEachStep(trial) {
  for (let step = 0; step <= 40; step++) {
    control.reset();
    control.wait = () => steps(3);
    await trial(step);
    await turn();
  }
}
const outcome = (promise) =>
  promise.then(
    (value) => ({ value }),
    (error) => ({ error }),
  );

test('a transaction aborted as it begins leaves no timer', async () => {
  await atEachStep(async (step) => {
    const ds = Dataset.memory();
    const controller = new AbortController();
    const begun = outcome(ds.beginTransaction({ signal: controller.signal, timeout: 60_000 }));
    await steps(step);
    controller.abort(new Error('stopped'));
    await (await begun).value?.rollback();
    await turn();
    assert.equal(timers(), 0, `step ${step}`);
    await ds.close();
  });
});

test('a match that fails and that nobody reads stays quiet', async (t) => {
  const unhandled = t.mock.fn();
  process.on('unhandledRejection', unhandled);
  t.after(() => process.off('unhandledRejection', unhandled));
  const ds = Dataset.memory();
  const tx = await ds.beginTransaction();
  await tx.rollback();
  const match = tx.match();
  await turn();
  assert.equal(unhandled.mock.callCount(), 0);
  await assert.rejects(match.toArray(), /Transaction has ended/);
  await ds.close();
});

test('a query that an abort overtakes fails with the reason alone', async (t) => {
  const unhandled = t.mock.fn();
  process.on('unhandledRejection', unhandled);
  t.after(() => process.off('unhandledRejection', unhandled));
  for (const of of ['dataset', 'transaction'])
    await atEachStep(async (step) => {
      const ds = Dataset.memory();
      await ds.addAll([quad(1), quad(2)]);
      const tx = of === 'transaction' ? await ds.beginTransaction() : undefined;
      const controller = new AbortController();
      const { signal } = controller;
      // the first batch holds every row, so closing the result needs no native call
      const rows = outcome((tx ?? ds).query(SELECT, { signal }).then((r) => r.toArray()));
      await steps(step);
      controller.abort(new Error('stopped'));
      const { value, error } = await rows;
      if (error) assert.equal(error.message, 'stopped', `${of} at step ${step}`);
      else assert.equal(value.length, 2);
      await turn();
      assert.deepEqual(unhandled.mock.calls, []);
      await ds.close();
    });
});

for (const [name, start] of Object.entries({
  'a query of a transaction': ({ tx }) => tx.query(SELECT, { batchSize: 1 }),
  'a match of a transaction': async ({ tx }) => void tx.match(),
  'a query': ({ ds }) => ds.query(SELECT, { batchSize: 1 }),
  'a prepared query': ({ prepared }) => prepared.select({}, { batchSize: 1 }),
}))
  for (const end of name.endsWith('transaction') ? ['commit', 'rollback', 'close'] : ['close'])
    test(`${name} that a ${end} overtakes leaves no result open`, async () => {
      await atEachStep(async (step) => {
        const ds = Dataset.memory();
        await ds.addAll([quad(1), quad(2), quad(3)]);
        const prepared = await ds.prepare(SELECT);
        const tx = name.endsWith('transaction') ? await ds.beginTransaction() : undefined;
        const started = outcome(start({ ds, tx, prepared }));
        await steps(step);
        await (end === 'close' ? ds.close() : tx[end]());
        await started;
        await turn();
        assert.equal(control.open().results, 0, `step ${step}`);
        await ds.close();
      });
    });

test('a query of a transaction that an abort overtakes leaves no result open', async () => {
  await atEachStep(async (step) => {
    const ds = Dataset.memory();
    await ds.addAll([quad(1), quad(2), quad(3)]);
    const tx = await ds.beginTransaction();
    const controller = new AbortController();
    const { signal } = controller;
    const started = outcome(tx.query(SELECT, { batchSize: 1, signal }));
    await steps(step);
    controller.abort(new Error('stopped'));
    const { value, error } = await started;
    if (error) assert.equal(error.message, 'stopped');
    await turn();
    // the transaction is still open, so it did not close the result itself
    assert.equal(control.open().results, 0, `step ${step}`);
    if (value) await assert.rejects(value.toArray(), { message: 'stopped' });
    await tx.rollback();
    await ds.close();
  });
});

test('a streaming load reports what it stored when an abort or a close overtakes it', async () => {
  for (const end of ['abort', 'close']) {
    const seen = new Set();
    await atEachStep(async (step) => {
      const catalog = Catalog.memory();
      const ds = await catalog.create('d');
      const other = await catalog.get('d');
      // the worker commits at this chunk, while the input stalls
      const input = (async function* () {
        yield 'commit';
        await new Promise(() => {});
      })();
      const controller = new AbortController();
      const load = outcome(ds.load(input, { format: 'nt', signal: controller.signal }));
      await steps(step);
      if (end === 'abort') controller.abort(new Error('stopped'));
      else await ds.close();
      const { value, error } = await load;
      assert.equal(await other.count(), error ? 0n : 1n, `${end} at step ${step}: ${error}`);
      if (value) assert.equal(value.inserted, 1n);
      seen.add(error === undefined);
      await catalog.close();
    });
    assert.equal(seen.size, 2, 'the abort came both before and after the commit');
  }
});

test('a transaction that begins while its dataset closes frees the writer', async () => {
  await atEachStep(async (step) => {
    const catalog = Catalog.memory();
    const ds = await catalog.create('d');
    const other = await catalog.get('d');
    const begun = outcome(ds.beginTransaction());
    await steps(step);
    await ds.close();
    await begun;
    await other.addAll([quad(1)], { noWait: true });
    await catalog.close();
  });
});

for (const [name, write] of Object.entries({
  update: (ds, o) => ds.update(UPDATE, o),
  add: (ds) => ds.add(quad(1)),
  addAll: (ds, o) => ds.addAll([quad(1)], o),
}))
  test(`${name} reports what it stored when a close or an abort overtakes it`, async () => {
    for (const end of name === 'add' ? ['close'] : ['close', 'abort'])
      await atEachStep(async (step) => {
        const catalog = Catalog.memory();
        const ds = await catalog.create('d');
        const other = await catalog.get('d');
        const controller = new AbortController();
        const written = outcome(write(ds, { signal: controller.signal }));
        await steps(step);
        if (end === 'abort') controller.abort(new Error('stopped'));
        else await ds.close();
        const { error } = await written;
        assert.equal(await other.count(), error ? 0n : 1n, `${end} at step ${step}: ${error}`);
        await catalog.close();
      });
  });

test('a clone or a restore reports whether the catalog holds it when an abort overtakes it', async () => {
  for (const method of ['clone', 'restore'])
    await atEachStep(async (step) => {
      const catalog = Catalog.memory();
      const ds = await catalog.create('d');
      const repository = await Repository.open({ name: 'r', type: 'fs', path: 'unused' });
      await ds.backups(repository).create('saved');
      const controller = new AbortController();
      const { signal } = controller;
      const made = outcome(
        method === 'clone'
          ? catalog.clone('d', 'made', { signal })
          : catalog.restore(repository, 'saved', 'made', { signal }),
      );
      await steps(step);
      controller.abort(new Error('stopped'));
      const { error } = await made;
      const held = (await catalog.list()).some((info) => info.name === 'made');
      assert.equal(held, error === undefined, `${method} at step ${step}: ${error}`);
      await catalog.close();
      await repository.close();
    });
});
