// Calls keep the options that they were called with when the caller changes its object
// meanwhile. `options.property.test.mjs` tries every call; these are its plainest cases. The
// addon is a stand-in in JavaScript.

import test from 'node:test';
import assert from 'node:assert/strict';
import { getEventListeners } from 'node:events';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const addon = fileURLToPath(new URL('./fixtures/memory-addon.cjs', import.meta.url));
process.env.SPARKLES_NODE_NATIVE = addon;
const { control } = createRequire(import.meta.url)(addon);
const { Catalog, Dataset, Repository, factory, parse, serialize } =
  await import('../dist/index.js');

const SELECT = 'SELECT * { ?s ?p ?o }';
const UPDATE = 'INSERT DATA { <urn:s> <urn:p> 1 }';
const turn = () => new Promise((resolve) => setImmediate(resolve));

for (const [name, start] of Object.entries({
  'ds.update': ({ ds }, o) => ds.update(UPDATE, o),
  'ds.waitForCommit': ({ ds }, o) => ds.waitForCommit(1, o),
  'ds.dumpToString': ({ ds }, o) => ds.dumpToString(o),
  'ds.algorithms.run': ({ ds }, o) => ds.algorithms.run({ algorithm: 'pageRank' }, o),
  'tx.update': ({ tx }, o) => tx.update(UPDATE, o),
  'catalog.restore': ({ catalog, repository }, o) =>
    catalog.restore(repository, 'saved', 'made', o),
  'catalog.runPolicy': ({ catalog }, o) => catalog.runPolicy({ name: 'p', repository: 'r' }, o),
  'repository.list': ({ repository }, o) => repository.list(o),
}))
  test(`${name} keeps the signal that it was called with`, async () => {
    control.reset();
    control.wait = turn;
    const catalog = Catalog.memory();
    const ds = await catalog.create('d');
    const repository = await Repository.open({ name: 'r', type: 'fs', path: 'unused' });
    await ds.backups(repository).create('saved');
    const tx = name.startsWith('tx') ? await ds.beginTransaction() : undefined;
    const controller = new AbortController();
    const options = { signal: controller.signal };
    const running = start({ catalog, ds, repository, tx }, options);
    // the caller reuses its object for another call, and then stops this one
    options.signal = new AbortController().signal;
    controller.abort(new Error('stopped'));
    await assert.rejects(running, { message: 'stopped' });
    await tx?.rollback();
    await catalog.close();
    await repository.close();
  });

test('a queued transaction update keeps the options that it was called with', async () => {
  control.reset();
  control.wait = turn;
  const ds = Dataset.memory();
  const tx = await ds.beginTransaction();
  const first = tx.update(UPDATE);
  const options = { baseIri: 'urn:first' };
  const second = tx.update(UPDATE, options);
  options.baseIri = 'urn:second';
  await Promise.all([first, second]);
  const sent = control.log.filter(([call]) => call === 'NativeTransaction.update');
  assert.equal(JSON.parse(sent[1][2]).baseIri, 'urn:first');
  await tx.rollback();
  await ds.close();
});

// options that a class or a shared default object gives, which a spread would drop
const SHAPES = {
  inherited: (options) => Object.create(options),
  'non-enumerable': (options) =>
    Object.defineProperties(
      {},
      Object.fromEntries(Object.entries(options).map(([key, value]) => [key, { value }])),
    ),
};
const quad = factory.quad(
  factory.namedNode('urn:s'),
  factory.namedNode('urn:p'),
  factory.literal(''),
);
for (const [shape, shaped] of Object.entries(SHAPES)) {
  test(`${shape} signals and timeouts stop a call`, async () => {
    control.reset();
    control.wait = turn;
    const catalog = Catalog.memory();
    const ds = await catalog.create('d');
    const prepared = await ds.prepare(SELECT);
    const stalled = async function* () {
      yield '';
      await new Promise(() => {});
    };
    const calls = {
      query: (o) => ds.query(SELECT, o),
      select: (o) => ds.select(SELECT, o),
      ask: (o) => ds.ask('ASK {}', o),
      explain: (o) => ds.explain(SELECT, o),
      queryToStream: (o) => ds.queryToStream(SELECT, o),
      'a stored query': (o) => ds.queries.run('q', {}, o),
      'a prepared query': (o) => prepared.select({}, o),
      'a prepared query without bindings': (o) => prepared.select(undefined, o),
      'a prepared cursor': (o) => prepared.cursor({}, o),
      'a transaction query': async (o) => {
        const tx = await ds.beginTransaction();
        try {
          return await tx.ask('ASK {}', o);
        } finally {
          await tx.rollback();
        }
      },
      update: (o) => ds.update(UPDATE, o),
      addAll: (o) => ds.addAll([quad], o),
      transaction: (o) => ds.transaction((tx) => tx.add(quad), o),
      load: (o) => ds.load('', o),
      'a streaming load': (o) => ds.load(stalled(), o),
      loadFiles: (o) => ds.loadFiles(['a'], o),
      prepare: (o) => ds.prepare('ASK {}', o),
      compact: (o) => ds.compact(o),
      changes: (o) => ds.changes(o).next(),
      dumpToString: (o) => ds.dumpToString(o),
      parse: (o) => parse(stalled(), o).next(),
      serialize: async (o) => new Response(serialize([quad], o)).text(),
    };
    for (const [name, call] of Object.entries(calls)) {
      const signal = AbortSignal.abort(new Error('stopped'));
      await assert.rejects(async () => call(shaped({ signal })), { message: 'stopped' }, name);
    }
    control.wait = () => new Promise((resolve) => setTimeout(resolve, 50));
    for (const name of [
      'query',
      'ask',
      'explain',
      'update',
      'addAll',
      'load',
      'a streaming load',
      'prepare',
      'parse',
    ])
      await assert.rejects(
        calls[name](shaped({ timeout: 5 })),
        { name: 'QueryTimeoutError' },
        name,
      );
    control.wait = turn;
    assert.equal(await ds.count(), 0n);
    await catalog.close();
  });
  test(`${shape} controls of a transaction reach the addon`, async () => {
    control.reset();
    control.wait = turn;
    const ds = Dataset.memory();
    await ds.addAll([quad], shaped({ ifHead: 0n, noWait: true, message: 'm' }));
    const [, wire] = control.log.find(([call]) => call === 'NativeDataset.begin');
    assert.deepEqual(JSON.parse(wire), { ifHead: '0', noWait: true, message: 'm' });
    await ds.close();
  });
}

for (const [shape, shaped] of Object.entries(SHAPES))
  test(`${shape} write controls reach the addon`, async () => {
    control.reset();
    control.wait = turn;
    const catalog = Catalog.memory();
    const ds = await catalog.create('d');
    const repository = await Repository.open({ name: 'r', type: 'fs', path: 'unused' });
    const sent = async (method, call, at = 2) => {
      control.log = [];
      await call();
      return JSON.parse(control.log.find(([name]) => name === method)[at]);
    };
    const message = { noWait: true, message: 'm' };
    assert.deepEqual(
      await sent('NativeDataset.update', () =>
        ds.update(UPDATE, shaped({ ...message, dryRun: true, ifHead: 0n })),
      ),
      { ...message, dryRun: true, ifHead: '0' },
    );
    const load = { ...message, format: 'nt', baseIri: 'urn:base', lenient: true };
    for (const [method, call, at] of [
      ['NativeDataset.loadBuffer', () => ds.load('', shaped(load)), 2],
      ['NativeDataset.loadPaths', () => ds.loadFiles(['a'], shaped(load)), 1],
    ])
      assert.deepEqual(await sent(method, call, at), load);
    assert.deepEqual(
      await sent('NativeDataset.admin', () => ds.compact(shaped({ noWait: true })), 3),
      { noWait: true },
    );
    const gc = await sent('NativeRepository.admin', () => repository.gc(shaped({ dryRun: true })));
    assert.equal(gc.dryRun, true);
    // calls without a dry run refuse one instead of writing
    for (const call of [
      () => ds.load('', shaped({ dryRun: true })),
      () => ds.addAll([quad], shaped({ dryRun: true })),
      () => ds.compact(shaped({ dryRun: true })),
      () => ds.compact(shaped({ ifHead: 0n })),
      () => ds.backups(repository).create('b', shaped({ dryRun: true })),
      () => catalog.restore(repository, 'b', 'made', shaped({ dryRun: true })),
    ])
      await assert.rejects(call, { name: 'UnsupportedError' });
    await catalog.close();
    await repository.close();
  });

test('a call reads each of its options once', async (t) => {
  control.reset();
  control.wait = turn;
  const ds = Dataset.memory();
  const repository = await Repository.open({ name: 'r', type: 'fs', path: 'unused' });
  // each getter gives its value once, and an unusable one after that
  const aborted = AbortSignal.abort(new Error('read twice'));
  const live = new AbortController().signal;
  const calls = {
    applyPatch: [
      (o) => ds.applyPatch('', o),
      { ifHead: [7n, 8n], dryRun: [undefined, true], signal: [live, aborted], timeout: [5000, 0] },
    ],
    'applyPatch without a head': [
      (o) => ds.applyPatch('', o),
      { ifHead: [undefined, 0n], dryRun: [undefined, true] },
    ],
    'repository.gc': [
      (o) => repository.gc(o),
      { dryRun: [true, false], signal: [live, aborted], timeout: [5000, 0] },
    ],
    'repository.list': [
      (o) => repository.list(o),
      { limit: [1, 2], signal: [live, aborted], timeout: [5000, 0] },
    ],
    queryToStream: [
      async (o) => new Response(await ds.queryToStream(SELECT, o)).text(),
      {
        maxBytes: [1 << 20, 0],
        chunkBytes: [1 << 16, 0],
        maxRows: [10, 0],
        signal: [live, aborted],
        timeout: [5000, 0],
      },
    ],
  };
  const sent = {};
  for (const [name, [call, fields]] of Object.entries(calls))
    await t.test(name, async () => {
      for (const enumerable of [true, false])
        for (const inherited of [true, false]) {
          const reads = {};
          const options = {};
          for (const [key, [first, later]] of Object.entries(fields))
            Object.defineProperty(options, key, {
              enumerable,
              get: () => ((reads[key] = (reads[key] ?? 0) + 1) === 1 ? first : later),
            });
          control.log = [];
          await call(inherited ? Object.create(options) : options);
          const once = Object.fromEntries(Object.keys(fields).map((key) => [key, 1]));
          assert.deepEqual(reads, once, `enumerable ${enumerable}, inherited ${inherited}`);
          sent[name] = control.log;
        }
    });
  const wire = (name, method, at) => JSON.parse(sent[name].find(([call]) => call === method)[at]);
  assert.equal(wire('applyPatch', 'NativeDataset.admin', 3).ifHead, '7');
  assert.deepEqual(wire('applyPatch without a head', 'NativeDataset.admin', 3), {});
  assert.equal(wire('repository.gc', 'NativeRepository.admin', 2).dryRun, true);
  assert.equal(wire('queryToStream', 'NativeDataset.queryStream', 2).maxRows, 10);
  await repository.close();
  await ds.close();
});

test('records without a prototype are copied', async () => {
  control.reset();
  control.wait = turn;
  const ds = Dataset.memory();
  const prefixes = Object.assign(Object.create(null), { a: 'urn:first' });
  const running = ds.algorithms.run({ algorithm: 'pageRank' }, { prefixes });
  prefixes.a = 'urn:second';
  await (await running).close();
  const [, , wire] = control.log.find(([call]) => call === 'NativeDataset.query');
  assert.deepEqual(JSON.parse(wire).prefixes, { a: 'urn:first' });
  await ds.close();
});

test('a clone or a restore with an invalid progress callback leaves nothing behind', async () => {
  control.reset();
  control.wait = turn;
  const catalog = Catalog.memory();
  const ds = await catalog.create('d');
  const repository = await Repository.open({ name: 'r', type: 'fs', path: 'unused' });
  await ds.backups(repository).create('saved');
  const { signal } = new AbortController();
  const timers = () => process.getActiveResourcesInfo().filter((kind) => kind === 'Timeout').length;
  const running = timers();
  const options = { signal, timeout: 60_000, onProgress: 'invalid' };
  for (const call of [
    () => catalog.clone('d', 'made', options),
    () => catalog.restore(repository, 'saved', 'made', options),
  ]) {
    await assert.rejects(call, TypeError);
    assert.equal(getEventListeners(signal, 'abort').length, 0);
    assert.equal(timers(), running);
  }
  await catalog.close();
  await repository.close();
});
