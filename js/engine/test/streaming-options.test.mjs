import test from 'node:test';
import assert from 'node:assert/strict';
import { TermCache, quadBatches } from '../dist/terms.js';
import { execFile } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import {
  Dataset,
  Bindings,
  BudgetExceededError,
  CancelledError,
  InvalidInputError,
  UnsupportedError,
  QueryTimeoutError,
  factory as f,
} from '../dist/index.js';
import { native } from '../dist/native.js';

function resource(t, obj) {
  t.after(() => obj.close());
  return obj;
}
const name = (v) => f.namedNode('urn:' + v);
const quad = (i, text = String(i)) => f.quad(name('s' + i), name('p'), f.literal(text));
const select = 'SELECT ?s ?o WHERE { ?s <urn:p> ?o }';
const describe = 'DESCRIBE <urn:a>';

test('DESCRIBE inherits sparse fields, honors explicit defaults and only lowers dataset limits', async (t) => {
  const ds = resource(t, Dataset.memory());
  await ds.update('INSERT DATA { <urn:a> <urn:p> _:b . _:b <urn:p> 1 . <urn:c> <urn:p> <urn:a> }');
  const count = async (queryable, options) =>
    (await (await queryable.construct(describe, options)).toArray()).length;
  await ds.settings.describe.set({ mode: 'scbd' });
  assert.equal((await (await ds.describe(describe)).toArray()).length, 3);
  for (const execution of ['eager', 'streaming']) {
    assert.equal(await count(ds, { execution, describe: { labels: false } }), 3);
    assert.equal(await count(ds, { execution, describe: 'cbd' }), 2);
    assert.equal(await count(ds, { execution, describe: 'outgoing' }), 1);
    assert.equal(await count(ds, { execution, describe: { maxTriples: 1 } }), 1);
  }
  await ds.settings.describe.set({ mode: 'scbd', maxTriples: 1 });
  assert.equal(await count(ds, { describe: { maxTriples: 100 } }), 1);
  await ds.settings.describe.reset();
  await ds.queries.put('stored', { query: describe });
  const cursor = await ds.queries.run(
    'stored',
    {},
    { execution: 'streaming', describe: 'scbd', batchSize: 1 },
  );
  assert.equal(cursor.size, undefined);
  assert.equal((await cursor.toArray()).length, 3);
  const pq = resource(t, await ds.prepare(describe));
  assert.equal((await (await pq.construct(undefined, { describe: 'scbd' })).toArray()).length, 3);
  assert.equal(
    (await (await pq.describe(undefined, { describe: 'outgoing' })).toArray()).length,
    1,
  );
  await assert.rejects(pq.cursor(undefined, { execution: 'eager' }), UnsupportedError);
  await ds.transaction(async (tx) => assert.equal(await count(tx, { describe: 'scbd' }), 3));
});

test('a DESCRIBE callback supplies the descriptions of every kind of read', async (t) => {
  const ds = resource(t, Dataset.memory());
  await ds.update('INSERT DATA { <urn:a> <urn:p> 1 ; <urn:q> 2 . <urn:c> <urn:p> 3 }');
  const text = 'DESCRIBE <urn:a> <urn:c>';
  const construct = 'CONSTRUCT WHERE { ?resource <urn:p> ?o }';
  let seen = [];
  const callback = (term) => {
    assert.equal(term.termType, 'NamedNode');
    seen.push(term.value);
    return construct;
  };
  const size = async (result) => (await (await result).toArray()).length;
  for (const execution of ['eager', 'streaming', 'auto']) {
    seen = [];
    assert.equal(await size(ds.describe(text, { execution, describe: callback })), 2);
    assert.deepEqual(seen.sort(), ['urn:a', 'urn:c']);
    const limited = { handler: callback, maxTriples: 1 };
    assert.equal(await size(ds.describe(text, { execution, describe: limited })), 1);
    const nothing = () => 'CONSTRUCT {} WHERE {}';
    assert.equal(await size(ds.describe(text, { execution, describe: nothing })), 0);
  }
  const pq = resource(t, await ds.prepare(text));
  assert.equal(await size(pq.describe(undefined, { describe: callback })), 2);
  await ds.transaction(async (tx) =>
    assert.equal(await size(tx.describe(text, { describe: callback })), 2),
  );
  const stream = await ds.queryToStream(text, { describe: callback, format: 'nt' });
  const written = await new Response(stream).text();
  assert.equal(written.trim().split('\n').length, 2);
  // the text may use the prefixes of the query's own options
  const short = {
    prefixes: { u: 'urn:' },
    describe: () => 'CONSTRUCT WHERE { ?resource u:p ?o }',
  };
  assert.equal(await size(ds.describe(text, short)), 2);
  // the callback belongs to one query
  assert.equal(await size(ds.describe(text)), 3);
  const queryDefaults = { describe: () => 'CONSTRUCT {} WHERE {}' };
  const defaults = resource(t, Dataset.memory({ queryDefaults }));
  await defaults.update('INSERT DATA { <urn:a> <urn:p> 1 }');
  assert.equal(await size(defaults.describe(describe)), 0);
});

test('a failed DESCRIBE callback fails its query and holds none past its controls', async (t) => {
  const ds = resource(t, Dataset.memory());
  await ds.update('INSERT DATA { <urn:a> <urn:p> 1 }');
  const run = async (callback, options) =>
    (await ds.describe(describe, { ...options, describe: callback })).toArray();
  await assert.rejects(
    run(() => {
      throw new RangeError('private text');
    }),
    (error) => /threw RangeError/.test(error.message) && !/private text/.test(error.message),
  );
  await assert.rejects(
    run(async () => 'CONSTRUCT WHERE { ?resource ?p ?o }'),
    /must answer synchronously/,
  );
  await assert.rejects(
    run(async () => {
      throw new Error('late');
    }),
    /must answer synchronously/,
  );
  await assert.rejects(
    run(() => 3),
    /returned number/,
  );
  await assert.rejects(
    run(() => null),
    /returned null/,
  );
  await assert.rejects(
    run(() => 'SELECT * { ?s ?p ?o }'),
    /CONSTRUCT/,
  );
  // An abort before a result exists rejects with its reason, and one that ends a pull of
  // a streamed result with a cancellation. A streamed result may exist before or after the
  // callback runs, so either can end a streaming query.
  const reason = new Error('stop');
  for (const [execution, expected] of [
    ['eager', (error) => error === reason],
    ['streaming', (error) => error === reason || error instanceof CancelledError],
  ]) {
    const controller = new AbortController();
    await assert.rejects(
      run(
        () => {
          controller.abort(reason);
          return 'CONSTRUCT WHERE { ?resource ?p ?o }';
        },
        { execution, signal: controller.signal },
      ),
      expected,
    );
  }
  for (const options of [{ handler: 3 }, { handler: () => '', mode: 'cbd' }])
    await assert.rejects(
      async () => ds.describe(describe, { describe: options }),
      InvalidInputError,
    );
  // a setting is stored with the dataset, which a function cannot be
  await assert.rejects(ds.settings.describe.set({ handler: () => '' }), UnsupportedError);
  await assert.rejects(ds.settings.describe.set(() => ''));
});

test('local options reject ignored controls and malformed values before execution', async (t) => {
  const ds = resource(t, Dataset.memory());
  for (const options of [
    { onProgress() {} },
    { describe: { foo: true } },
    { custom: true },
    { execution: 'eager', allowMaterialization: false },
  ])
    await assert.rejects(ds.query('ASK {}', options), UnsupportedError);
  for (const options of [
    { batchBytes: 0 },
    { batchSize: 2 ** 32 },
    { prefixes: [] },
    { baseIri: 1 },
    { bindings: new Map() },
    { describe: new Date() },
    { inference: { profile: 'unknown' } },
    { batchSize: 1.5 },
    { noCache: 'yes' },
    { describe: null },
    { describe: [] },
    { describe: 'bad' },
    { describe: { labels: 0 } },
    { describe: { maxDepth: 2 ** 32 } },
    { describe: { maxTriples: NaN } },
  ])
    await assert.rejects(ds.query('ASK {}', options), InvalidInputError);
  for (const request of [
    ds.explain('ASK {}', { execution: 'auto' }),
    ds.info({ maxRows: 3 }),
    ds.settings.describe.set({ mode: 'outgoing' }, { message: 'ignored' }),
    ds.queryToStream('ASK {}', { factory: f }),
    ds.update('INSERT DATA {}', { onProgress() {} }),
    ds.cloneToMemory('clone', { inference: { mode: 'off' } }),
    ds.graph.groups({}, { at: 1 }),
    ds.queries.run('unknown', {}, { execution: 'eager', allowMaterialization: false }),
  ])
    await assert.rejects(request, UnsupportedError);
  const report = await ds.explain('ASK {}');
  assert.equal(report.algebra, report.text);
  assert.equal((await ds.settings.describe.get()).mode, 'cbd');
});

test('unsupported administration conditions cannot overwrite a stored query', async (t) => {
  const ds = resource(t, Dataset.memory());
  const { stored } = await ds.queries.put('guarded', { query: select });
  for (const options of [{ ifRevision: 7 }, { ifMatch: 'stale' }, { ifHead: 0 }]) {
    await assert.rejects(ds.queries.put('guarded', { query: describe }, options), UnsupportedError);
    assert.deepEqual(await ds.queries.get('guarded'), stored);
  }
  await assert.rejects(ds.history.commits({ ifRevision: 7 }), UnsupportedError);
  await assert.rejects(ds.evidence.configure({}, { ifRevision: 7 }), UnsupportedError);
  await assert.rejects(ds.evidence.holds({ ifRevision: 7 }), UnsupportedError);
  await assert.rejects(ds.ontology.summary({ limit: 5 }), UnsupportedError);
  const changed = await ds.queries.put(
    'guarded',
    { query: describe },
    { ifVersion: stored.version },
  );
  assert.notEqual(changed.stored.version, stored.version);
});

test('transaction reads inherit only applicable dataset defaults', async (t) => {
  const ds = resource(
    t,
    Dataset.memory({
      queryDefaults: {
        execution: 'auto',
        noWait: true,
        at: 'head',
        allowMaterialization: false,
        prefixes: { ex: 'urn:' },
        batchSize: 1,
      },
    }),
  );
  await ds.transaction(async (tx) => {
    await tx.add(quad(1));
    assert.equal((await (await tx.select('SELECT ?s WHERE { ?s ex:p ?o }')).toArray()).length, 1);
    assert.equal((await (await tx.describe('DESCRIBE ex:s1')).toArray()).length, 1);
    for (const options of [
      { execution: 'auto' },
      { at: 'head' },
      { noWait: true },
      { allowMaterialization: false },
    ])
      await assert.rejects(
        tx.select(select, options),
        (e) => e instanceof InvalidInputError || e instanceof UnsupportedError,
      );
  });
  assert.equal(ds.options.queryDefaults.at, 'head');
  assert.equal(ds.options.queryDefaults.execution, 'auto');
});

test('local defaults are copied and query overrides do not change later or prepared reads', async (t) => {
  const defaults = { prefixes: { ex: 'urn:' }, batchSize: 1, describe: { mode: 'scbd' } };
  const a = resource(t, Dataset.memory({ queryDefaults: defaults }));
  defaults.prefixes.ex = 'urn:other:';
  defaults.batchSize = 5;
  const b = resource(t, Dataset.memory({ queryDefaults: defaults }));
  const q = 'ASK { ex:s1 ex:p "1" }';
  await Promise.all([a.add(quad(1)), b.add(quad(1))]);
  assert.deepEqual(await Promise.all([a.ask(q), b.ask(q)]), [true, false]);
  assert.equal(await a.ask(q, { prefixes: defaults.prefixes }), false);
  assert.equal(await resource(t, await a.prepare(q)).ask(), true);
  assert.equal(await a.ask(q), true);
  assert.equal(a.batchLimits().batchSize, 1);
  assert.equal(b.batchLimits().batchSize, 5);
});

test('wire batches include header, dictionary, UTF-8, aliases and cells, with one oversized row alone', async (t) => {
  const ds = resource(t, Dataset.memory());
  const source = Array.from({ length: 25 }, (_, i) =>
    quad(i, '😀'.repeat(i === 11 ? 2048 : 13) + i),
  );
  await ds.addAll(source);
  const limit = 316;
  const wide = 'SELECT ?s ?o (?o AS ?a) (?o AS ?b) (?o AS ?c) ?u WHERE { ?s <urn:p> ?o }';
  const graph = 'CONSTRUCT { ?s <urn:p> ?o } WHERE { ?s <urn:p> ?o }';
  const read = async (handle, bytes) => {
    let count = 0,
      large = 0;
    try {
      while (true) {
        const batch = handle.takeFirst() ?? (await handle.nextBatch(100, bytes));
        if (!batch) break;
        const { text, data } = batch;
        const size = Buffer.byteLength(text) + data.byteLength;
        if (size > bytes) {
          assert.equal(data[1], 1);
          large++;
        }
        count += data[1];
        if (data[3]) break;
      }
    } finally {
      await handle.close();
    }
    assert.equal(count, source.length);
    assert.equal(large, bytes === 1 ? count : 1);
  };
  for (const execution of ['eager', 'streaming']) {
    for (const text of [wide, graph]) {
      const handle = await ds.handle.query(
        text,
        JSON.stringify({ execution, firstBatch: [100, limit] }),
        new native.Cancellation(),
      );
      await read(handle, limit);
      const result = await ds.query(text, { execution, batchBytes: limit });
      const rows = await result.toArray();
      const actual = rows.map((r) => {
        if (r instanceof Bindings) {
          assert.equal(r.get('o'), r.get('c'));
          assert.equal(r.get('u'), undefined);
          return r.get('o').value;
        }
        return r.object.value;
      });
      assert.deepEqual(actual.sort(), source.map((q) => q.object.value).sort());
    }
  }
  for (const n of [1, limit])
    await read(await ds.handle.matched('[null,null,null,null]', 100, n), n);
});

test('native words remain owned by the recipient after close, and an unclaimed first batch is released', async (t) => {
  const ds = resource(t, Dataset.memory());
  await ds.addAll(Array.from({ length: 1200 }, (_, i) => quad(i)));
  const match = () => ds.handle.matched('[null,null,null,null]', 600, 1 << 20);
  const unused = await match();
  await unused.close();
  assert.equal(unused.takeFirst(), null);
  const handle = await match();
  const { data } = handle.takeFirst();
  assert.ok(data.length > 4096);
  const snapshot = data.slice();
  const later = await handle.nextBatch(600, 1 << 20);
  assert.notEqual(later.data.buffer, data.buffer);
  later.data.fill(0);
  await handle.close();
  await ds.close();
  assert.deepEqual(data, snapshot);
});

test('a batch must fit its copied terms together under the query limit', async (t) => {
  const ds = resource(t, Dataset.memory());
  const input = Array.from({ length: 36 }, (_, i) => quad(i, 'x'.repeat(64 << 10) + i));
  await ds.addAll(input);
  for (const execution of ['eager', 'streaming']) {
    const read = async (batchSize) => {
      const rows = await ds.select(select, {
        execution,
        batchSize,
        batchBytes: 4 << 20,
        maxMemoryBytes: 2 << 20,
      });
      return (await rows.toArray()).length;
    };
    assert.equal(await read(1), input.length);
    await assert.rejects(read(input.length), BudgetExceededError);
  }
});

test('wire memory refusal survives cursor close in terminal statistics', async (t) => {
  const ds = resource(t, Dataset.memory());
  await ds.addAll(Array.from({ length: 36 }, (_, i) => quad(i, 'x'.repeat(64 << 10) + i)));
  for (const [method, query] of [
    ['select', select],
    ['construct', 'CONSTRUCT { ?s <urn:p> ?o } WHERE { ?s <urn:p> ?o }'],
    ['construct', 'CONSTRUCT { GRAPH <urn:g> { ?s <urn:p> ?o } } WHERE { ?s <urn:p> ?o }'],
  ]) {
    const rows = await ds[method](query, {
      execution: 'streaming',
      batchSize: 36,
      batchBytes: 4 << 20,
      maxMemoryBytes: 2 << 20,
    });
    let message;
    await assert.rejects(rows.next(), (error) => {
      message = error.message;
      return error instanceof BudgetExceededError;
    });
    await rows.close();
    const { stats, sentRows } = await rows.stats();
    assert.equal(stats.status, 'failed');
    assert.equal(stats.error, message);
    assert.equal(sentRows, 0);
  }
});

test('external query buffers survive cursor and dataset closure', async (t) => {
  const ds = resource(t, Dataset.memory());
  await ds.addAll(Array.from({ length: 1200 }, (_, i) => quad(i)));
  const saved = [];
  for (const execution of ['eager', 'streaming']) {
    for (const query of [
      select,
      'CONSTRUCT { ?s <urn:p> ?o } WHERE { ?s <urn:p> ?o }',
      'CONSTRUCT { GRAPH <urn:g> { ?s <urn:p> ?o } } WHERE { ?s <urn:p> ?o }',
    ]) {
      const handle = await ds.handle.query(
        query,
        JSON.stringify({ execution, firstBatch: [1024, 1 << 20] }),
        new native.Cancellation(),
      );
      const { data } = handle.takeFirst() ?? (await handle.nextBatch(1024, 1 << 20));
      assert.ok(data.length > 4096);
      saved.push([new Uint32Array(data.buffer), data.slice()]);
      await handle.close();
    }
  }
  await ds.close();
  for (const [view, expected] of saved) assert.deepEqual(view, expected);
});

test('input batches bound encoded bytes and retain input order across oversized literals', async () => {
  const input = Array.from({ length: 40 }, (_, i) => quad(i, '𐐀'.repeat(i === 14 ? 400 : 11) + i));
  const limits = { batchSize: 8, batchBytes: 460 };
  const cache = new TermCache();
  const seen = [];
  let oversized = 0;
  for await (const batch of quadBatches(input, limits, new AbortController().signal)) {
    const { text, data } = cache.encode(batch);
    const bytes = Buffer.byteLength(text) + 4 * (4 + data[1] * 4 + data[2] * data[3]);
    assert.ok(data[2] <= limits.batchSize);
    if (bytes > limits.batchBytes) {
      assert.equal(data[2], 1);
      oversized++;
    }
    seen.push(...batch);
  }
  assert.equal(oversized, 1);
  assert.deepEqual(seen, input);
});

test('a slow consumer receives the prefetched final batch and lazy rows own only their cells', async () => {
  let calls = 0;
  const ds = Dataset.memory();
  const source = [quad(0, 'first retained lexical form'), quad(1), quad(2), quad(3)];
  await ds.addAll(source);
  const custom = {
    ...f,
    literal(...args) {
      calls++;
      return f.literal(...args);
    },
  };
  const r = await ds.select(select + ' ORDER BY ?s', {
    execution: 'eager',
    batchSize: 2,
    factory: custom,
  });
  const first = (await r.next()).value;
  await r.prefetched;
  const rest = await r.toArray();
  await ds.close();
  assert.equal(rest.length, 3);
  assert.equal(calls, 0);
  assert.ok(Array.isArray(first.cells));
  assert.equal(first.cells.length, 2);
  const copy = first.detach();
  assert.equal(copy.constructor, Bindings);
  assert.equal(copy.get('o').value, source[0].object.value);
  assert.ok(copy.equals(first));
  assert.equal(calls, 1);
  assert.equal(rest.at(-1).get('s').value, 'urn:s3');
});

test(
  'streaming quad input yields, probes pin the call-time snapshot and close interrupts stalled input',
  { timeout: 10000 },
  async (t) => {
    const ds = resource(t, Dataset.memory({ queryDefaults: { batchSize: 8, batchBytes: 256 } }));
    const q = quad(1);
    let turns = 0;
    function* input() {
      setImmediate(() => turns++);
      for (let i = 0; i < 200; i++) {
        if (i === 100) assert.ok(turns > 0);
        yield q;
      }
    }
    assert.equal((await ds.addAll(input())).inserted, 1n);
    turns = 0;
    assert.deepEqual(await ds.hasAll(input()), Array(200).fill(true));
    const answers = await ds.hasAll(
      (async function* () {
        yield q;
        await ds.delete(q);
        for (let i = 0; i < 100; i++) yield q;
      })(),
    );
    assert.deepEqual(answers, Array(101).fill(true));
    assert.deepEqual(await ds.hasAll([q]), [false]);
    let returned = false;
    const stalled = {
      [Symbol.asyncIterator]() {
        return this;
      },
      next() {
        return new Promise(() => {});
      },
      return() {
        returned = true;
      },
    };
    await assert.rejects(ds.hasAll(stalled, { timeout: 20 }), QueryTimeoutError);
    assert.ok(returned);
    returned = false;
    const pending = assert.rejects(ds.hasAll(stalled), /closing/);
    await ds.close();
    await pending;
    assert.ok(returned);
  },
);

test('whole loads preserve input by default and transfer only private complete buffers', async (t) => {
  const ds = resource(t, Dataset.memory());
  const source = new TextEncoder().encode('<urn:a> <urn:p> "😀" .\n' + ' '.repeat(128 << 10));
  const copy = source.slice();
  const load = ds.load(copy, { format: 'nt' });
  copy.fill(0);
  assert.equal((await load).inserted, 1n);
  assert.equal(copy.length, source.length);
  for (const view of [source.subarray(1), new Uint8Array(new SharedArrayBuffer(16))])
    await assert.rejects(ds.load(view, { format: 'nt', transfer: true }), InvalidInputError);
  await assert.rejects(ds.load('text', { transfer: true }), UnsupportedError);
  await assert.rejects(
    ds.load(source, { format: 'nt', timeout: 0, transfer: true }),
    QueryTimeoutError,
  );
  assert.ok(source.byteLength > 0);
  const alias = source.subarray(1);
  const transferred = ds.load(source, { format: 'nt', transfer: true });
  assert.equal(alias.length, 0);
  assert.equal((await transferred).inserted, 0n);
  await assert.rejects(ds.load(source, { format: 'nt' }), InvalidInputError);
  const prefix = '<urn:b> <urn:p> "';
  const value = 'x'.repeat(16383 - prefix.length) + '😀' + 'é'.repeat(70000);
  await ds.load(prefix + value + '" .', { format: 'nt' });
  assert.ok(await ds.has(f.quad(name('b'), name('p'), f.literal(value))));
});

test(
  'a producer of empty chunks yields to load timeouts and releases the writer',
  { timeout: 5000 },
  async (t) => {
    const ds = resource(t, Dataset.memory());
    let ended = false;
    async function* empty() {
      try {
        while (true) yield '';
      } finally {
        ended = true;
      }
    }
    await assert.rejects(ds.load(empty(), { format: 'nt', timeout: 30 }), QueryTimeoutError);
    assert.ok(ended);
    assert.ok(await ds.add(quad(1)));
  },
);

test(
  'concurrent full-consumption streams measure loop delay and external memory',
  { timeout: 60000 },
  async (t) => {
    const { stdout } = await promisify(execFile)(
      process.execPath,
      [fileURLToPath(new URL('./stream-sample.mjs', import.meta.url))],
      { timeout: 55000, signal: t.signal },
    );
    const sample = JSON.parse(stdout);
    assert.equal(sample.streams, 8);
    assert.ok(sample.samples > 0);
    assert.ok(sample.p99Ms > 0 && sample.p99Ms <= sample.maxMs);
    assert.ok(sample.reads >= sample.streams);
    assert.ok(sample.externalPeak - sample.externalBaseline < 128 << 20);
    t.diagnostic(stdout);
  },
);

test('automatic batches keep dictionary references, detached rows and a plan after close', async (t) => {
  const ds = resource(t, Dataset.memory());
  const text = 'é🪐\u0000';
  const source = Array.from({ length: 19 }, (_, i) => quad(i, text));
  await ds.addAll(source);
  const query = await ds.select(select, { batchSize: 2 });
  const rows = await query.toArray();
  assert.equal(rows.length, source.length);
  assert.equal((await query.stats()).sentRows, rows.length);
  assert.ok(query.plan);
  assert.equal(rows[0].get('o').value, text);
  assert.equal(rows.at(-1).get('o').value, text);
  assert.equal(new Set(rows.map((r) => r.get('s').value)).size, source.length);
});

test('automatic SELECT returns the first frame and transmits a repeated term only once', async (t) => {
  const ds = resource(t, Dataset.memory());
  const open = (rows) =>
    ds.handle.query(
      'SELECT ?v WHERE { VALUES ?v { <urn:shared> <urn:shared> <urn:shared> } }',
      JSON.stringify({ execution: 'auto', continueTerms: true, firstBatch: [rows, 1 << 20] }),
      new native.Cancellation(),
    );
  const tiny = resource(t, await open(8192));
  assert.equal(Object.hasOwn(JSON.parse(tiny.summary()), 'plan'), false);
  const first = tiny.takeFirst();
  assert.equal(first.data[1], 3);
  assert.equal(first.data[3] & 1, 1);
  assert.equal(tiny.takeFirst(), null);
  assert.deepEqual(JSON.parse(tiny.plan()), JSON.parse(tiny.info()).plan);

  const split = resource(t, await open(2));
  const head = split.takeFirst();
  assert.equal(head.data[1], 2);
  assert.equal(head.data[3], 0);
  const tail = await split.nextBatch(2, 1 << 20);
  assert.equal(tail.data[3] >>> 1, head.data[0] - 1);
  assert.equal(tail.data[3] & 1, 1);
  assert.equal(tail.text, '');
  assert.equal(tail.data[0], 1);
  assert.equal(tail.data.at(-1), head.data.at(-1));
});

test('continued rows detach large neighbors across dictionary resets', async (t) => {
  const ds = resource(t, Dataset.memory());
  const literals = Array.from({ length: 6 }, (_, i) => String(i).repeat(800_000));
  // Frame two references frame one. Frame three exceeds the cumulative 4 MiB
  // retention cap, so frame four must define its terms again.
  const values = [0, 1, 2, 0, 1, 2, 3, 4, 5, 3, 4, 5];
  await ds.addAll(values.map((v, i) => quad(String(i).padStart(2, '0'), literals[v])));
  const result = await ds.select(select + ' ORDER BY ?s', {
    batchSize: 3,
    batchBytes: 8 << 20,
  });
  // Observe actual continuation flags so an eager fallback or unshared
  // dictionary cannot make this retention check pass accidentally.
  const continued = [];
  const decode = result.decode.bind(result);
  result.decode = (frame) => {
    continued.push(frame.data[3] >>> 1 !== 0);
    return decode(frame);
  };
  const held = [];
  let index = 0;
  for await (const row of result) {
    if (index++ % 3 === 0) held.push(row);
  }
  assert.equal(index, values.length);
  assert.deepEqual(continued, [true, true, false]);
  assert.equal(held.length, 4);
  for (const [i, row] of held.entries()) {
    assert.equal(row.cells.length, 2);
    assert.equal(row.get('o').value, literals[values[3 * i]]);
  }
});
