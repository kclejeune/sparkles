// The wire batches of results: the first batch comes with the result, a drained result
// needs no native close, quads travel as four term cells, and decoded items are handed
// out in order without waiting for the queue.
import test from 'node:test';
import assert from 'node:assert/strict';
import { Dataset, configure, factory as f } from '../dist/index.js';

const ex = (l) => f.namedNode(`http://example.org/${l}`);
const XSD = 'http://www.w3.org/2001/XMLSchema#';

function quads() {
  const out = [];
  for (let i = 0; i < 40; i++) {
    const s = i % 3 ? ex(`s${i % 7}`) : f.blankNode(`b${i % 5}`);
    const g = i % 4 === 0 ? f.defaultGraph() : i % 4 === 1 ? ex('g1') : ex(`g${i % 4}`);
    const o =
      i % 5 === 0
        ? f.literal(`v${i}`, 'en-gb')
        : i % 5 === 1
          ? f.literal(String(i), f.namedNode(XSD + 'integer'))
          : i % 5 === 2
            ? f.literal(`w${i}`, { language: 'ar', direction: 'rtl' })
            : i % 5 === 3
              ? f.literal(`plain ${i}`)
              : ex(`o${i}`);
    out.push(f.quad(s, ex(`p${i % 3}`), o, g));
  }
  return out;
}

const key = (q) =>
  [q.subject, q.predicate, q.object, q.graph]
    .map(
      (t) =>
        `${t.termType}|${t.value}|${t.language ?? ''}|${t.direction ?? ''}|${t.datatype?.value ?? ''}`,
    )
    .join(' ');

async function filled() {
  const ds = Dataset.memory();
  await ds.addAll(quads());
  return ds;
}

test('match gives back every term kind across batches of any size', async () => {
  const ds = await filled();
  try {
    // blank node labels are the store's, so they are compared by kind only
    const unlabel = (k) => k.replace(/BlankNode\|[^ ]*/g, 'BlankNode');
    const want = quads().map(key).map(unlabel).sort();
    for (const size of [1, 3, 7, 1024]) {
      configure({ batchSize: size });
      const got = (await ds.match().toArray()).map(key).map(unlabel).sort();
      assert.deepEqual(got, want);
      const named = await ds.match(null, null, null, ex('g1')).toArray();
      assert(named.length > 0 && named.every((q) => q.graph.equals(ex('g1'))));
      assert(named.every((q) => q.termType === 'Quad'));
    }
  } finally {
    configure({ batchSize: 1024 });
    await ds.close();
  }
});

test('has, a first match and CONSTRUCT quads', async () => {
  const ds = await filled();
  try {
    const q = quads()[7];
    assert.equal(await ds.has(q), true);
    assert.equal(await ds.has(f.quad(q.subject, q.predicate, ex('nothing'), q.graph)), false);
    for await (const m of ds.match(ex('s1'), null, null, null)) {
      assert(m.subject.equals(ex('s1')));
      break;
    }
    const r = await ds.construct(
      'CONSTRUCT { ?s ?p ?o } WHERE { GRAPH <http://example.org/g1> { ?s ?p ?o } }',
    );
    const triples = await r.toArray();
    assert(triples.length > 0);
    assert(triples.every((t) => t.termType === 'Quad' && t.graph.termType === 'DefaultGraph'));
  } finally {
    await ds.close();
  }
});

test('next() calls made at once resolve in order', async () => {
  const ds = await filled();
  try {
    configure({ batchSize: 4 });
    const r = await ds.select('SELECT ?o WHERE { GRAPH ?g { ?s ?p ?o } } ORDER BY STR(?o)');
    const expected = (
      await (
        await ds.select('SELECT ?o WHERE { GRAPH ?g { ?s ?p ?o } } ORDER BY STR(?o)')
      ).toArray()
    ).map((b) => b.get('o').value);
    const pending = [];
    for (let i = 0; i < expected.length + 2; i++) pending.push(r.next());
    const results = await Promise.all(pending);
    assert.deepEqual(
      results.filter((x) => !x.done).map((x) => x.value.get('o').value),
      expected,
    );
    assert(results.slice(expected.length).every((x) => x.done));
  } finally {
    configure({ batchSize: 1024 });
    await ds.close();
  }
});

test('a drained result still reports its statistics and closes cleanly', async () => {
  const ds = await filled();
  try {
    for (const execution of ['eager', 'streaming']) {
      const r = await ds.select('SELECT * WHERE { ?s ?p ?o }', { execution });
      const rows = await r.toArray();
      assert.equal(rows.length, quads().filter((q) => q.graph.termType === 'DefaultGraph').length);
      assert.ok(await r.stats());
      await r.close();
    }
  } finally {
    await ds.close();
  }
});

test('a match runs inline in memory and on the pool on disk, with the same answers', async () => {
  const { mkdtemp, rm } = await import('node:fs/promises');
  const { tmpdir } = await import('node:os');
  const { join } = await import('node:path');
  const dir = await mkdtemp(join(tmpdir(), 'sparkles-batches-'));
  const memory = await filled();
  const disk = await Dataset.open(join(dir, 'db'));
  try {
    await disk.addAll(quads());
    for (const ds of [memory, disk]) {
      // more matches than the inline first batch of 16
      const all = await ds.match(null, ex('p1'), null, null).toArray();
      assert.equal(all.length, quads().filter((q) => q.predicate.equals(ex('p1'))).length);
      assert.equal(await ds.has(quads()[11]), true);
      // a term that cannot be a subject fails when the matches are read, as before
      await assert.rejects(ds.match(f.literal('x'), null, null, null).toArray());
    }
    await memory.close();
    assert.throws(() => memory.match());
  } finally {
    await disk.close();
    await rm(dir, { recursive: true, force: true });
  }
});

test('a result is read one batch ahead from its second batch on', async () => {
  const ds = Dataset.memory();
  try {
    const rows = Array.from({ length: 30 }, (_, i) => i);
    await ds.addAll(rows.map((i) => f.quad(ex(`r${i}`), ex('p'), f.literal(`${i} é`))));
    const text = 'SELECT ?s ?o WHERE { ?s ?p ?o } ORDER BY ?s';
    for (const execution of ['eager', 'streaming']) {
      const open = async () => {
        const result = await ds.select(text, { execution, batchSize: 4 });
        const request = result.request;
        const seen = { requests: 0, open: 0, most: 0 };
        result.request = function () {
          seen.requests++;
          seen.most = Math.max(seen.most, ++seen.open);
          return request.call(this).finally(() => seen.open--);
        };
        return { result, seen };
      };
      const whole = await open();
      const values = (await whole.result.toArray()).map((b) => b.get('o').value);
      const want = rows.map((i) => [`r${i}`, `${i} é`]).sort(([a], [b]) => (a < b ? -1 : 1));
      assert.deepEqual(
        values,
        want.map(([, o]) => o),
      );
      assert.equal(whole.seen.most, 1);

      // The first batch came with the result. Half of it asks for the second, and no
      // third is asked for until the caller has reached the second.
      const early = await open();
      const first = early.seen.requests;
      for (let i = 0; i < 4; i++) await early.result.next();
      await new Promise((resolve) => setTimeout(resolve, 20));
      const second = early.seen.requests;
      assert.ok(second - first <= 2);
      await early.result.next();
      assert.equal(early.seen.requests, second + 1);
      await early.result.close();
      assert.equal((await early.result.next()).done, true);

      const aborted = new AbortController();
      const reason = new Error('stop');
      const stopped = await ds.select(text, { execution, batchSize: 4, signal: aborted.signal });
      for (let i = 0; i < 5; i++) await stopped.next();
      aborted.abort(reason);
      await assert.rejects(stopped.next(), (e) => e === reason);
    }
  } finally {
    await ds.close();
  }
});

test('terms survive batches of plain text, other scripts and few characters', async () => {
  const ds = Dataset.memory();
  try {
    const values = ['', 'a', 'é', '𐐀', '\u0000', 'x'.repeat(300), 'é'.repeat(300), 'ÿ', '日本'];
    await ds.addAll(values.map((v, i) => f.quad(ex(`t${i}`), ex('p'), f.literal(v))));
    for (const batchSize of [1, 2, 100]) {
      const got = new Map();
      const query = 'SELECT ?s ?o WHERE { ?s ?p ?o }';
      for await (const row of await ds.select(query, { batchSize }))
        got.set(row.get('s').value, row.get('o').value);
      values.forEach((v, i) => assert.equal(got.get(ex(`t${i}`).value), v));
    }
    for (const [i, v] of values.entries()) {
      const [q] = await ds.match(ex(`t${i}`)).toArray();
      assert.equal(q.object.value, v);
    }
  } finally {
    await ds.close();
  }
});
