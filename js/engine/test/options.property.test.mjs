// A caller may reuse or change its option objects as soon as a call returns, before the
// promise settles. Each trial makes a call twice, once with options that nobody touches and
// once with options that change after a few promise steps, and compares what crossed to the
// addon, the outcome and the listeners left on the caller's signal.
//
// The addon is a stand-in in JavaScript, so these tests need no Rust build. The seed is fixed,
// and `PBT_SEED`, `PBT_MAX_RUNS` and `PBT_REPLAY` change it.

import assert from 'node:assert/strict';
import { getEventListeners } from 'node:events';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';

const addon = fileURLToPath(new URL('./fixtures/memory-addon.cjs', import.meta.url));
process.env.SPARKLES_NODE_NATIVE = addon;
const { control } = createRequire(import.meta.url)(addon);
const { Catalog, Dataset, Repository, factory, parse, serialize } =
  await import('../dist/index.js');

const options = { seed: 20261227, failureDir: 'none', maxRuns: 1500, timeout: 120_000 };
const S = factory.namedNode('urn:s');
const P = factory.namedNode('urn:p');
const quad = (n) => factory.quad(S, P, factory.literal(`${n}`));
const UPDATE = 'INSERT DATA { <urn:s> <urn:p> 1 }';
const SELECT = 'SELECT * { ?s ?p ?o }';

const query = {
  timeout: 60_000,
  baseIri: 'urn:base',
  prefixes: { a: 'urn:a:' },
  bindings: { s: S },
  maxRows: 100,
  batchSize: 2,
  execution: 'eager',
  defaultGraph: ['urn:g'],
  inference: { mode: 'demand', profile: 'rdfs' },
};
const update = { timeout: 60_000, baseIri: 'urn:base', prefixes: { a: 'urn:a:' } };
const commit = { timeout: 60_000, message: 'm', noWait: true };
const operation = { timeout: 60_000 };
const rows = async (result) => (await (await result).toArray()).length;
const first = async (iterable, n) => {
  const events = [];
  for await (const event of iterable) if (events.push(event) === n) break;
  return events.length;
};
const text = async (stream) => {
  let all = '';
  for await (const chunk of stream) all += Buffer.from(chunk).toString();
  return all;
};
const policy = { name: 'p', repository: 'r', schedule: 'daily', datasets: ['one', 'x*'] };
const request = { algorithm: 'pageRank', projection: { predicates: ['urn:p'] } };

/**
 * Each call with the objects that it takes from the caller. The last of them is the options,
 * which also get a signal unless `signal` is false.
 */
const CALLS = {
  // datasets
  query: [({ ds }, o) => rows(ds.query(SELECT, o)), [query]],
  queryAt: [({ ds }, o) => rows(ds.query(SELECT, o)), [{ at: new Date(0), batchBytes: 100 }]],
  streaming: [({ ds }, o) => rows(ds.query(SELECT, o)), [{ batchSize: 1, execution: 'streaming' }]],
  ask: [({ ds }, o) => ds.ask('ASK {}', o), [query]],
  construct: [({ ds }, o) => rows(ds.construct('CONSTRUCT', o)), [query]],
  explain: [({ ds }, o) => ds.explain(SELECT, o), [{ timeout: 60_000, prefixes: { a: 'urn:a:' } }]],
  prepare: [
    async ({ ds }, o) => rows((await ds.prepare(SELECT, o)).select()),
    [{ timeout: 60_000, baseIri: 'urn:base', prefixes: { a: 'urn:a:' } }],
  ],
  prepared: [
    ({ prepared }, bindings, o) => rows(prepared.select(bindings, o)),
    [{ s: S }, { timeout: 60_000, batchSize: 2, defaultGraph: ['urn:g'] }],
  ],
  cursor: [
    ({ prepared }, bindings, o) => rows(prepared.cursor(bindings, o)),
    [{ s: S }, { timeout: 60_000, batchSize: 2 }],
  ],
  runQuery: [
    ({ ds }, params, o) => rows(ds.queries.run('q', params, o)),
    [{ a: 1 }, { ...query, version: 2 }],
  ],
  update: [({ ds }, o) => ds.update(UPDATE, o), [{ ...update, ...commit }]],
  updateHead: [({ ds }, o) => ds.update(UPDATE, o), [{ ifHead: 0n, dryRun: { changes: 3 } }]],
  addAll: [({ ds }, o) => ds.addAll([quad(8), quad(9)], o), [commit]],
  replace: [({ ds }, o) => ds.replace([quad(8), quad(9)], o), [commit]],
  hasAll: [({ ds }, o) => ds.hasAll([quad(1), quad(8)], o), [operation]],
  transaction: [({ ds }, o) => ds.transaction((tx) => tx.add(quad(8)), o), [commit]],
  begin: [
    async ({ ds }, o) => {
      const tx = await ds.beginTransaction(o);
      await tx.update(UPDATE);
      return tx.commit();
    },
    [commit],
  ],
  load: [
    ({ ds }, o) => ds.load('', o),
    [{ ...commit, format: 'ttl', toGraph: factory.namedNode('urn:g'), lenient: true }],
  ],
  loadStream: [
    ({ ds }, o) => ds.load(new Blob(['a', 'b']).stream(), o),
    [{ ...commit, format: 'ttl', baseIri: 'urn:base' }],
  ],
  loadFiles: [({ ds }, paths, o) => ds.loadFiles(paths, o), [['a', 'b'], { ...commit }]],
  waitForCommit: [({ ds }, o) => ds.waitForCommit(1, o), [operation]],
  changes: [
    ({ ds }, o) => first(ds.changes(o), 2),
    [{ timeout: 60_000, after: 1, maxCommits: 3, maxQuads: 4 }],
  ],
  dump: [
    ({ ds }, o) => text(ds.dump(o)),
    [{ timeout: 60_000, format: 'nq', maxBytes: 99, chunkBytes: 2048 }],
  ],
  dumpToFile: [({ ds }, o) => ds.dumpToFile('f', o), [{ timeout: 60_000, format: 'nq' }]],
  dumpToString: [({ ds }, o) => ds.dumpToString(o), [{ timeout: 60_000, maxBytes: 99 }]],
  queryToStream: [
    async ({ ds }, o) => text(await ds.queryToStream(SELECT, o)),
    [{ ...query, accept: 'text/csv', maxBytes: 99, chunkBytes: 2048 }],
  ],
  compact: [({ ds }, o) => ds.compact(o), [{ timeout: 60_000, maxMemoryBytes: 1 << 20 }]],
  cloneToMemory: [
    async ({ ds }, o) => (await ds.cloneToMemory('c', o)).count(),
    [{ timeout: 60_000, graphs: ['urn:g'], at: 2, jobs: false }],
  ],
  cloneTo: [({ ds }, o) => ds.cloneTo('path', o), [{ timeout: 60_000, jobs: true }]],
  backup: [({ ds }, o) => ds.backup('path', o), [operation]],
  createBackup: [
    ({ ds, repository }, o) => ds.backups(repository).create('b', o),
    [{ timeout: 60_000, note: 'n', datasetName: 'd' }],
  ],
  listBackups: [({ ds, repository }, o) => ds.backups(repository).list(o), [operation]],
  // administration of several steps, or with arguments of its own
  runAlgorithm: [({ ds }, r, o) => rows(ds.algorithms.run(r, o)), [request, query]],
  algorithmStats: [({ ds }, r, o) => ds.algorithms.stats(r, o), [request, operation]],
  writeAlgorithm: [({ ds }, r, o) => ds.algorithms.runWrite(r, o), [request, { author: 'a' }]],
  historyChanges: [({ ds }, o) => ds.history.changes(1, o), [{ maxCommits: 3, maxQuads: 4 }]],
  createBranch: [({ ds }, o) => ds.branches.create('b', o), [{ timeout: 60_000, at: 1 }]],
  axioms: [
    ({ ds }, o) => first(ds.ontology.axioms(o), 3),
    [{ timeout: 60_000, batch: 1, type: ['SubClassOf'], about: 'urn:c' }],
  ],
  stats: [({ ds }, o) => ds.stats(o), [{ timeout: 60_000, at: 'head' }]],
  // transactions, whose requests wait for the ones before them
  txQuery: [({ tx }, o) => rows(tx.query(SELECT, o)), [{ ...query, execution: undefined }]],
  txAsk: [({ tx }, o) => tx.ask('ASK {}', o), [{ timeout: 60_000, prefixes: { a: 'urn:a:' } }]],
  txUpdate: [({ tx }, o) => tx.update(UPDATE, o), [update]],
  txStats: [({ tx }, r, o) => tx.algorithmStats(r, o), [request, operation]],
  // catalogs and repositories
  create: [
    async ({ catalog }, o) => (await catalog.create('new', o)).count(),
    [{ kind: 'mem' }],
    { signal: false },
  ],
  clone: [
    async ({ catalog }, o) => (await catalog.clone('one', 'copy', o)).count(),
    [{ timeout: 60_000, jobs: true }],
  ],
  restore: [
    async ({ catalog, repository }, o) =>
      (await catalog.restore(repository, 'saved', 'restored', o)).count(),
    [operation],
  ],
  runPolicy: [({ catalog }, p, o) => catalog.runPolicy(p, o), [policy, operation]],
  applyRetention: [
    ({ catalog }, p, o) => catalog.applyRetention(p, o),
    [policy, { dryRun: false }],
    { signal: false },
  ],
  addRepository: [
    ({ catalog }, c) => catalog.repositories.add(c),
    [{ name: 'r' }],
    { signal: false },
  ],
  repositoryList: [
    ({ repository }, o) => repository.list(o),
    [{ timeout: 60_000, dataset: 'd', limit: 3 }],
  ],
  repositoryGc: [({ repository }, o) => repository.gc(o), [{ timeout: 60_000, dryRun: true }]],
  repositoryVerify: [
    ({ repository }, names, o) => repository.verify(names, o),
    [['a', 'b'], operation],
  ],
  restoreToDir: [({ repository }, o) => repository.restoreToDir('saved', 'path', o), [operation]],
  // streams of RDF, which start with their first read
  parse: [
    (_, o) => first(parse('', o), 9),
    [{ timeout: 60_000, format: 'ttl', baseIri: 'urn:base', lenient: true }],
  ],
  serialize: [(_, o) => text(serialize([quad(1)], o)), [{ timeout: 60_000, format: 'nt' }]],
  // openings, whose options the handles keep
  openDataset: [
    async (_, o) => {
      const ds = await Dataset.open('path', o);
      return [ds.options, await rows(ds.query(SELECT))];
    },
    [{ readOnly: false, cacheBytes: 9, queryDefaults: { prefixes: { a: 'urn:a:' }, maxRows: 9 } }],
    { signal: false },
  ],
  openCatalog: [
    async (_, o) => {
      const catalog = await Catalog.open('path', o);
      return (await catalog.create('d')).options;
    },
    [{ cacheBytes: 9, queryDefaults: { prefixes: { a: 'urn:a:' }, batchSize: 9 } }],
    { signal: false },
  ],
  openRepository: [
    async (_, c, o) => void (await Repository.open(c, o)),
    [{ name: 'r', type: 'fs', path: 'p' }, { init: false }],
    { signal: false },
  ],
};

const plain = (value) => value && Object.getPrototypeOf(value) === Object.prototype;
const copy = (value) => {
  if (value instanceof Date) return new Date(value);
  if (Array.isArray(value)) return value.map(copy);
  if (!plain(value)) return value;
  return Object.fromEntries(Object.entries(value).map(([key, part]) => [key, copy(part)]));
};
/** Change what the caller owns in place: its objects, arrays and dates, but not its terms. */
function spoil(object, how) {
  if (Array.isArray(object)) return void object.push('urn:spoiled');
  for (const [key, value] of Object.entries(object)) {
    if (value instanceof Date) value.setTime(1e12);
    else if (Array.isArray(value) || plain(value)) spoil(value, how);
    if (how === 'delete') delete object[key];
    else if (how === 'replace' && !(value instanceof AbortSignal)) {
      if (typeof value === 'number') object[key] = 1;
      else if (typeof value === 'boolean') object[key] = !value;
      else if (typeof value === 'string') object[key] = 'urn:spoiled';
    }
  }
}
const timers = () => process.getActiveResourcesInfo().filter((kind) => kind === 'Timeout').length;
const steps = async (n) => {
  for (let i = 0; i < n; i++) await null;
};

/** Make one call in a fresh world, with what crossed to the addon and what came of it. */
async function call(name, { spoiled, abortAt, latency }) {
  control.reset();
  let turn = 0;
  control.wait = () => steps(latency[turn++ % latency.length]);
  const [invoke, defaults, { signal = true } = {}] = CALLS[name];
  const catalog = Catalog.memory();
  const one = await catalog.create('one');
  const ds = Dataset.memory();
  await ds.addAll([quad(1), quad(2), quad(3), quad(4), quad(5)]);
  const repository = await catalog.repositories.open('r');
  await one.backups(repository).create('saved');
  const env = { catalog, ds, repository };
  if (name.startsWith('tx')) env.tx = await ds.beginTransaction();
  env.prepared = await ds.prepare(SELECT);
  control.log = [];

  const given = defaults.map(copy);
  const controller = new AbortController();
  if (signal) given.at(-1).signal = controller.signal;
  const running = timers();
  // requests of a transaction wait for the ones before them, long after the call returned
  const earlier = name.startsWith('tx') ? env.tx.update(UPDATE) : null;
  const pending = Promise.resolve(invoke(env, ...given)).then(
    (value) => ({ value }),
    (error) => ({ error: `${error?.name}: ${error?.message}` }),
  );
  const changes = [];
  if (spoiled) {
    const change = () => {
      for (const object of given) spoil(object, spoiled.how);
      // another signal, which must never act on the call
      if (signal && spoiled.how !== 'delete')
        given.at(-1).signal = AbortSignal.abort(new Error('spoiled'));
    };
    if (spoiled.steps === 0) change();
    else changes.push(steps(spoiled.steps).then(change));
  }
  if (signal && abortAt !== null)
    changes.push(steps(abortAt).then(() => controller.abort(new Error('stopped'))));
  await Promise.all(changes);
  const outcome = await pending;
  await earlier;
  await new Promise((resolve) => setImmediate(resolve));
  // a composite signal counts as no listener, and time that passed is not a difference
  const listeners = getEventListeners(controller.signal, 'abort').length;
  const leakedTimers = timers() - running;
  const log = control.log.map((entry) =>
    entry.map((part) =>
      part.replace(/"timeout":(\d+)/, (_, ms) => `"timeout":${Math.ceil(ms / 10_000)}`),
    ),
  );
  if (env.tx) await env.tx.rollback();
  await Promise.all([ds.close(), catalog.close()]);
  return { ...outcome, log, listeners, leakedTimers };
}

propTest(
  'a change to the options after a call reaches neither the addon nor the outcome',
  options,
  property(
    gen.constantFrom(...Object.keys(CALLS)),
    gen.record({
      how: gen.constantFrom('replace', 'delete', 'signal'),
      steps: gen.int({ min: 0, max: 30 }),
    }),
    gen.option(gen.int({ min: 0, max: 60 })),
    gen.array(gen.int({ min: 0, max: 8 }), { minLength: 1, maxLength: 4 }),
    async (name, spoiled, abortAt, latency, cx) => {
      const untouched = await call(name, { abortAt, latency });
      if (abortAt === null) assert.equal(untouched.error, undefined, untouched.error);
      assert.equal(untouched.listeners, 0, 'a listener outlived its call');
      assert.equal(untouched.leakedTimers, 0, 'a timer outlived its call');
      if (untouched.error) cx.collect('aborted');
      assert.deepEqual(await call(name, { spoiled, abortAt, latency }), untouched);
    },
  ).cover('aborted', 10),
);
