import test from 'node:test';
import assert from 'node:assert/strict';
import { TermCache, quadBatches } from '../dist/terms.js';
import { monitorEventLoopDelay, performance } from 'node:perf_hooks';
import {
  Dataset,
  Bindings,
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
    const ds = resource(t, Dataset.memory({ queryDefaults: { batchSize: 64, batchBytes: 16384 } }));
    const count = 1024;
    await ds.addAll(Array.from({ length: count }, (_, i) => quad(i, '😀'.repeat(32) + i)));
    const delay = monitorEventLoopDelay({ resolution: 1 });
    const baseline = process.memoryUsage().external;
    let peak = baseline,
      reads = 0;
    const measure = setInterval(() => {
      peak = Math.max(peak, process.memoryUsage().external);
    }, 2);
    const until = performance.now() + Number(process.env.SPARKLES_NODE_STREAM_MS ?? 200);
    delay.enable();
    try {
      await Promise.all(
        Array.from({ length: 8 }, async () => {
          do {
            const rows = await ds.select(select, { execution: 'streaming' });
            let seen = 0;
            for await (const row of rows) {
              assert.equal(row.get('o').value, '😀'.repeat(32) + row.get('s').value.slice(5));
              seen++;
            }
            assert.equal(seen, count);
            reads++;
          } while (performance.now() < until);
        }),
      );
    } finally {
      clearInterval(measure);
      delay.disable();
    }
    assert.ok(delay.count > 0);
    assert.ok(reads >= 8);
    assert.ok(peak - baseline < 128 << 20);
    t.diagnostic(
      JSON.stringify({
        streams: 8,
        reads,
        rows: reads * count,
        p99Ms: delay.percentile(99) / 1e6,
        maxMs: delay.max / 1e6,
        externalBaseline: baseline,
        externalPeak: peak,
        externalEnd: process.memoryUsage().external,
      }),
    );
  },
);
