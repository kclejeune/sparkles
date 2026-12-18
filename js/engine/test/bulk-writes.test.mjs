// The one-call paths of whole-dataset and pattern writes, single-quad writes, named graph
// listing, in-memory loads and result draining, each checked against what the general
// paths answer, in memory and on disk.
import test from 'node:test';
import assert from 'node:assert/strict';
import { chmod, mkdir, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { once } from 'node:events';
import { Readable } from 'node:stream';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { setTimeout as sleep } from 'node:timers/promises';
import { brotliCompressSync, gzipSync } from 'node:zlib';
import { randomBytes } from 'node:crypto';
import {
  CancelledError,
  ConflictError,
  Dataset,
  InvalidInputError,
  PermissionDeniedError,
  QueryTimeoutError,
  RdfSyntaxError,
  Transaction,
  factory as f,
} from '../dist/index.js';

const ex = (l) => f.namedNode(`http://example.org/${l}`);
const XSD = 'http://www.w3.org/2001/XMLSchema#';

const key = (t) =>
  t.termType === 'Quad'
    ? [t.subject, t.predicate, t.object, t.graph].map(key).join(' ')
    : `${t.termType}|${t.value}|${t.language ?? ''}|${t.datatype?.value ?? ''}`;
// a blank node read back has the store's label, not the one it was written with
const keys = (items) => items.map((t) => key(t).replace(/BlankNode\|[^|]*/g, 'BlankNode|')).sort();

/** Quads over the default graph, two IRI graphs and one blank node graph. */
function quads() {
  const out = [];
  for (let i = 0; i < 24; i++) {
    const g =
      i % 4 === 0
        ? f.defaultGraph()
        : i % 4 === 1
          ? ex('g1')
          : i % 4 === 2
            ? ex('g2')
            : f.blankNode('graph');
    const o = i % 2 ? f.literal(String(i), f.namedNode(XSD + 'integer')) : ex(`o${i}`);
    out.push(f.quad(ex(`s${i % 5}`), ex(`p${i % 3}`), o, g));
  }
  return out;
}

/** A dataset in memory and one on disk, each with `quads()`. */
async function each(t, body) {
  const dir = await mkdtemp(join(tmpdir(), 'sparkles-node-bulk-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  for (const [name, open] of [
    ['memory', async () => Dataset.memory()],
    ['disk', () => Dataset.open(join(dir, 'ds'))],
  ]) {
    const ds = await open();
    try {
      await ds.addAll(quads());
      await body(ds, name);
    } finally {
      await ds.close();
    }
  }
}

test('graphs() lists each non-empty named graph once', async (t) => {
  await each(t, async (ds, name) => {
    const graphs = await ds.graphs();
    const named = new Map();
    for await (const q of ds.match())
      if (q.graph.termType !== 'DefaultGraph') named.set(key(q.graph), q.graph);
    assert.deepEqual(keys(graphs), keys([...named.values()]), name);
    assert.equal(graphs.length, 3, name);
    await ds.clearGraph(ex('g2'));
    assert.deepEqual(
      keys(await ds.graphs()),
      keys([...named.values()].filter((g) => !g.equals(ex('g2')))),
      name,
    );
    await ds.clear();
    assert.deepEqual(await ds.graphs(), [], name);
  });
});

test('clear(), clearGraph(), replace() and removeMatches() remove what match() gives', async (t) => {
  await each(t, async (ds, name) => {
    const all = quads();
    const inGraph = (g) => all.filter((q) => q.graph.equals(g));

    // a named graph, the default graph and a blank node graph
    let r = await ds.clearGraph(ex('g1'));
    assert.equal(r.deleted, BigInt(inGraph(ex('g1')).length), name);
    assert.equal(r.receipt.committed, true, name);
    r = await ds.clearGraph(f.defaultGraph());
    assert.equal(r.deleted, BigInt(inGraph(f.defaultGraph()).length), name);
    const [blank] = (await ds.graphs()).filter((g) => g.termType === 'BlankNode');
    r = await ds.clearGraph(blank);
    assert.equal(r.deleted, BigInt(inGraph(f.blankNode('graph')).length), name);
    assert.equal(await ds.count(), BigInt(inGraph(ex('g2')).length), name);
    r = await ds.clearGraph(ex('nothing'));
    assert.equal(r.deleted, 0n, name);
    await assert.rejects(ds.clearGraph(f.literal('x')), InvalidInputError, name);

    // replace removes every quad and adds the new ones in one commit
    const before = (await ds.info()).head.seq;
    const changed = await ds.replace(all.slice(0, 5));
    assert.equal(changed.deleted, BigInt(inGraph(ex('g2')).length), name);
    assert.equal(changed.inserted, 5n, name);
    assert.equal((await ds.info()).head.seq, before + 1n, name);
    assert.deepEqual(keys(await ds.match().toArray()), keys(all.slice(0, 5)), name);

    // removeMatches through the RDF/JS store
    await ds.clear();
    await ds.addAll(all);
    const expected = all.filter((q) => !q.predicate.equals(ex('p1')));
    const removing = ds.store().removeMatches(null, ex('p1'), null, null);
    await once(removing, 'end');
    assert.deepEqual(keys(await ds.match().toArray()), keys(expected), name);

    // remove(stream) in batches, with quads that are not there
    const extra = Array.from({ length: 5000 }, (_, i) =>
      f.quad(ex(`bulk${i}`), ex('p'), f.literal(String(i)), ex('bulk')),
    );
    await ds.addAll(extra);
    const removal = ds
      .store()
      .remove(Readable.from([...extra, f.quad(ex('absent'), ex('p'), ex('o'))]));
    await once(removal, 'end');
    assert.deepEqual(keys(await ds.match().toArray()), keys(expected), name);

    r = await ds.clear();
    assert.equal(r.deleted, BigInt(expected.length), name);
    assert.equal(await ds.count(), 0n, name);
  });
});

test('a union default graph clears the first graph of each triple, as matching it gives', async () => {
  const ds = Dataset.memory({ unionDefaultGraph: true });
  try {
    const q = (g) => f.quad(ex('s'), ex('p'), ex('o'), g);
    await ds.addAll([q(ex('a')), q(ex('b'))]);
    const matched = (await ds.match(null, null, null, f.defaultGraph()).toArray()).length;
    const { deleted } = await ds.clearGraph(f.defaultGraph());
    assert.equal(deleted, BigInt(matched));
    assert.equal(await ds.count(), 2n - BigInt(matched));
  } finally {
    await ds.close();
  }
});

test('transaction deleteAll and removeMatching see the transaction’s own writes', async () => {
  const ds = Dataset.memory();
  try {
    const all = quads();
    await ds.transaction(async (tx) => {
      assert.equal(await tx.addAll(all), BigInt(all.length));
      assert.equal(await tx.removeMatching(null, null, null, ex('g1')), 6n);
      assert.equal(await tx.deleteAll(all.slice(0, 4)), 3n);
      assert.equal(await tx.deleteAll(all.slice(0, 4)), 0n);
      assert.deepEqual(
        keys(await tx.match(null, null, null, ex('g1')).toArray()),
        [],
        'the transaction sees its own removals',
      );
    });
    assert.equal(await ds.count(), BigInt(all.length - 6 - 3));
  } finally {
    await ds.close();
  }
});

test('ds.add and ds.delete commit one quad each and keep their errors', async (t) => {
  await each(t, async (ds, name) => {
    const q = f.quad(ex('new'), ex('p'), f.literal('x', 'en'), ex('g'));
    const head = (await ds.info()).head.seq;
    assert.equal(await ds.add(q), true, name);
    assert.equal(await ds.add(q), false, name);
    assert.equal(await ds.has(q), true, name);
    assert.equal((await ds.info()).head.seq, head + 1n, name);
    assert.equal(await ds.delete(q), true, name);
    assert.equal(await ds.delete(q), false, name);
    assert.equal(await ds.has(q), false, name);
    // blank nodes are labelled per transaction, so each add makes a node
    const b = f.quad(f.blankNode('x'), ex('p'), ex('o'));
    assert.equal(await ds.add(b), true, name);
    assert.equal(await ds.add(b), true, name);
    assert.equal(await ds.delete(b), false, name);
    // many single writes in a row, some in flight together
    const many = Array.from({ length: 50 }, (_, i) => f.quad(ex(`m${i}`), ex('p'), ex('o')));
    assert.deepEqual(
      await Promise.all(many.map((m) => ds.add(m))),
      many.map(() => true),
      name,
    );
    assert.deepEqual(
      await Promise.all(many.map((m) => ds.delete(m))),
      many.map(() => true),
      name,
    );
    const bad = { ...q, predicate: { termType: 'Literal', value: 'bad' } };
    await assert.rejects(ds.add(bad), InvalidInputError, name);
    await ds.transaction(async () => {
      await assert.rejects(ds.add(q), ConflictError, name);
      await assert.rejects(ds.delete(q), ConflictError, name);
    });
  });
  const ro = Dataset.memory({ readOnly: true });
  await assert.rejects(ro.add(f.quad(ex('s'), ex('p'), ex('o'))), PermissionDeniedError);
  await assert.rejects(ro.delete(f.quad(ex('s'), ex('p'), ex('o'))), PermissionDeniedError);
  await ro.close();
  const closed = Dataset.memory();
  await closed.close();
  await assert.rejects(closed.add(f.quad(ex('s'), ex('p'), ex('o'))), InvalidInputError);
});

test('ds.add waits for an open transaction and is cancelled by close', async () => {
  const ds = Dataset.memory();
  const tx = await ds.beginTransaction();
  const q = f.quad(ex('s'), ex('p'), ex('o'));
  const waiting = ds.add(q);
  await tx.add(f.quad(ex('t'), ex('p'), ex('o')));
  await tx.commit();
  assert.equal(await waiting, true);
  assert.equal(await ds.count(), 2n);
  const held = await ds.beginTransaction();
  const blocked = ds.add(f.quad(ex('late'), ex('p'), ex('o')));
  const closing = ds.close();
  await assert.rejects(blocked);
  await closing;
  void held;
});

test('ds.load of a string, a Buffer and a Uint8Array uses one commit each', async (t) => {
  await each(t, async (ds, name) => {
    await ds.clear();
    const text = '<urn:s> <urn:p> "héllo" .\n<urn:s> <urn:p> "2" .\n';
    let r = await ds.load(text, { format: 'nt' });
    assert.equal(r.inserted, 2n, name);
    assert.equal(r.receipt.committed, true, name);
    r = await ds.load(Buffer.from('<urn:b> <urn:p> <urn:o> .'), { format: 'nt' });
    assert.equal(r.inserted, 1n, name);
    r = await ds.load(new TextEncoder().encode('<urn:c> <urn:p> <urn:o> <urn:g> .'), {
      format: 'nq',
    });
    assert.equal(r.inserted, 1n, name);
    r = await ds.load('<a> <urn:p> 1 .', {
      format: 'ttl',
      baseIri: 'http://example.org/',
      toGraph: ex('into'),
    });
    assert.equal(r.inserted, 1n, name);
    assert.equal(
      await ds.has(
        f.quad(
          ex('a'),
          f.namedNode('urn:p'),
          f.literal('1', f.namedNode(XSD + 'integer')),
          ex('into'),
        ),
      ),
      true,
      name,
    );
    assert.equal(await ds.count(), 5n, name);
    const literal = await ds.select(
      'SELECT ?o WHERE { <urn:s> <urn:p> ?o FILTER(isLiteral(?o) && lang(?o) = "") } ORDER BY ?o',
    );
    assert.deepEqual(
      (await literal.toArray()).map((b) => b.get('o').value).sort(),
      ['2', 'héllo'],
      name,
    );
    // a malformed load changes nothing
    await assert.rejects(ds.load('<urn:x> <urn:p> "x" .\nBROKEN', { format: 'nt' }), name);
    assert.equal(await ds.count(), 5n, name);
    // gzip bytes held whole
    const { gzipSync } = await import('node:zlib');
    r = await ds.load(gzipSync('<urn:z> <urn:p> <urn:o> .'), {
      format: 'nt',
      compression: 'gzip',
    });
    assert.equal(r.inserted, 1n, name);
    const events = [];
    await ds.load('<urn:y> <urn:p> <urn:o> .', {
      format: 'nt',
      onProgress: (e) => events.push(e.fraction),
    });
    assert.equal(events.at(-1), 1, name);
  });
  const ro = Dataset.memory({ readOnly: true });
  await assert.rejects(ro.load('<urn:s> <urn:p> 1 .', { format: 'ttl' }), PermissionDeniedError);
  await ro.close();
});

test('toArray drains whole batches and matches iteration', async (t) => {
  await each(t, async (ds, name) => {
    const extra = Array.from({ length: 300 }, (_, i) =>
      f.quad(ex(`row${i}`), ex('v'), f.literal(String(i % 7), f.namedNode(XSD + 'integer'))),
    );
    await ds.addAll(extra);
    const text =
      'SELECT ?s ?v ?a ?b ?c ?d WHERE { ?s <http://example.org/v> ?v BIND(1 AS ?a) BIND(?v AS ?b) OPTIONAL { ?s <urn:none> ?c } BIND(STR(?v) AS ?d) } ORDER BY ?s';
    for (const batchSize of [1, 7, 64, 1000]) {
      const iterated = [];
      for await (const b of await ds.select(text, { batchSize })) iterated.push(b);
      const drained = await (await ds.select(text, { batchSize })).toArray();
      assert.equal(drained.length, 300, `${name} ${batchSize}`);
      assert.deepEqual(
        drained.map((b) => [...b].map(([k, v]) => `${k.value}=${key(v)}`).join(',')),
        iterated.map((b) => [...b].map(([k, v]) => `${k.value}=${key(v)}`).join(',')),
        `${name} ${batchSize}`,
      );
      // a variable lookup through the shared index, and unbound and unknown names
      const row = drained[3];
      assert.equal(row.get('v').datatype.value, XSD + 'integer', name);
      assert.equal(row.get('?b').value, row.get('v').value, name);
      assert.equal(row.get('c'), undefined, name);
      assert.equal(row.get('nope'), undefined, name);
      assert.equal(row.has('c'), false, name);
      assert.equal(row.size, 5, name);
    }
    // a result partly read by next() hands the rest to toArray in order
    const r = await ds.select(text, { batchSize: 10 });
    const first = await r.next();
    const rest = await r.toArray();
    assert.equal(rest.length, 299, name);
    assert.notEqual(key(rest[0].get('s')), key(first.value.get('s')), name);
    // quads too
    const matched = await ds.match(null, ex('v')).toArray();
    assert.equal(matched.length, 300, name);
  });
});

test('an eager SELECT sends each distinct term of a batch once', async () => {
  const ds = Dataset.memory();
  try {
    const rows = Array.from({ length: 200 }, (_, i) =>
      f.quad(ex(`s${i % 4}`), ex('p'), f.literal(String(i % 3), f.namedNode(XSD + 'integer'))),
    );
    await ds.addAll(rows);
    const r = await ds.select('SELECT ?s ?o ?u WHERE { ?s ?p ?o OPTIONAL { ?s <urn:none> ?u } }', {
      execution: 'eager',
      batchSize: 1000,
    });
    const all = await r.toArray();
    assert.equal(all.length, 12);
    // decoded terms are cached per batch, so equal cells are the same object
    const bySubject = new Map();
    for (const b of all) {
      const s = b.get('s');
      if (bySubject.has(s.value)) assert.equal(bySubject.get(s.value), s);
      else bySubject.set(s.value, s);
      assert.equal(b.get('u'), undefined);
      assert.equal(b.get('o').datatype.value, XSD + 'integer');
    }
    assert.equal(bySubject.size, 4);
    const r2 = await ds.select('SELECT DISTINCT ?o WHERE { ?s ?p ?o } ORDER BY ?o', {
      execution: 'eager',
    });
    assert.deepEqual(
      (await r2.toArray()).map((b) => b.get('o').value),
      ['0', '1', '2'],
    );
  } finally {
    await ds.close();
  }
});

test('ds.load of a Uint8Array over shared memory loads a private copy', async () => {
  const ds = Dataset.memory();
  try {
    const text = new TextEncoder().encode('<urn:s> <urn:p> "shared" .\n');
    const shared = new Uint8Array(new SharedArrayBuffer(text.length + 8), 4, text.length);
    shared.set(text);
    const r = await ds.load(shared, { format: 'nt' });
    assert.equal(r.inserted, 1n);
    assert.equal(
      await ds.has(f.quad(f.namedNode('urn:s'), f.namedNode('urn:p'), f.literal('shared'))),
      true,
    );
    // the addon never reads shared memory itself
    const cancel = new (await import('../dist/native.js')).native.Cancellation();
    assert.throws(
      () => ds.handle.loadBuffer(shared, '{"format":"nt"}', cancel),
      /shared memory|none of these types/,
    );
    assert.equal(await ds.count(), 1n);
  } finally {
    await ds.close();
  }
});

test('a duplicate or empty buffered load into a nonempty dataset inserts nothing', async (t) => {
  await each(t, async (ds, name) => {
    const text = '<urn:dup> <urn:p> <urn:o> .\n';
    assert.equal((await ds.load(text, { format: 'nt' })).inserted, 1n, name);
    const count = await ds.count();
    for (const input of [
      text,
      Buffer.from(text),
      new TextEncoder().encode(text),
      '',
      new Uint8Array(),
    ]) {
      const r = await ds.load(input, { format: 'nt' });
      assert.equal(r.inserted, 0n, `${name} ${typeof input} ${input.length}`);
      assert.equal(r.receipt.committed, false, name);
    }
    assert.equal(await ds.count(), count, name);
  });
});

test('a small buffered load stays transactional and leaves the prefixes alone', async (t) => {
  // An empty dataset in memory with a temporary directory it cannot write: a rebuild
  // would need the directory, while a transaction does not.
  const dir = await mkdtemp(join(tmpdir(), 'sparkles-node-ro-'));
  t.after(async () => {
    await chmod(dir, 0o700).catch(() => {});
    await rm(dir, { recursive: true, force: true });
  });
  const ro = join(dir, 'ro');
  await mkdir(ro);
  await chmod(ro, 0o500);
  const script = `
    import { Dataset } from ${JSON.stringify(new URL('../dist/index.js', import.meta.url).href)};
    const ds = Dataset.memory();
    const r = await ds.load('<urn:s> <urn:p> <urn:o> .', { format: 'nt' });
    process.stdout.write(String(r.inserted) + ' ' + String(await ds.count()));
    await ds.close();
  `;
  const { stdout } = await promisify(execFile)(
    process.execPath,
    ['--input-type=module', '-e', script],
    { env: { ...process.env, TMPDIR: ro } },
  );
  assert.equal(stdout, '1 1');

  // a Turtle document's prefixes are not recorded by a load below the bulk path, which
  // records a load all the same, in its receipt and in the history
  await each(t, async (ds, name) => {
    const before = await ds.prefixes.list();
    const r = await ds.load('@prefix zz: <http://example.org/zz#> . zz:a zz:b zz:c .', {
      format: 'ttl',
    });
    assert.equal(r.inserted, 1n, name);
    assert.equal(r.receipt.commit.kind, 'load', name);
    assert.equal(r.receipt.commit.bulk, false, name);
    assert.equal((await ds.history.commit()).kind, 'load', name);
    assert.deepEqual(await ds.prefixes.list(), before, name);
  });
  // into an empty dataset too
  const ds = Dataset.memory();
  try {
    const r = await ds.load('<urn:s> <urn:p> <urn:o> .', { format: 'nt' });
    assert.equal(r.receipt.commit.kind, 'load');
    assert.equal(r.receipt.commit.bulk, false);
    assert.equal((await ds.history.commit()).kind, 'load');
  } finally {
    await ds.close();
  }
});

/** N-Triples of `n` quads about `prefix`, which gzip compresses well. */
function regular(prefix, n) {
  const lines = [];
  for (let i = 0; i < n; i++)
    lines.push(`<http://example.org/${prefix}/${i}> <http://example.org/p> "${i}" .`);
  return lines.join('\n') + '\n';
}

test('a compressed buffered load into an empty dataset is sized by its decoded bytes', async () => {
  // the store's loader inserts a stream of up to 8 MiB into an empty store in a
  // transaction and rebuilds the store for a longer one, whatever its compressed length
  for (const [n, bulk] of [
    [130_000, false],
    [170_000, true],
  ]) {
    const text = regular('gz', n);
    assert.equal(text.length > 8 << 20, bulk);
    const bytes = gzipSync(text);
    assert.ok(bytes.length < 2 << 20);
    const ds = Dataset.memory();
    try {
      const r = await ds.load(bytes, { format: 'nt', compression: 'gzip' });
      assert.equal(r.inserted, BigInt(n));
      assert.equal(r.receipt.commit.kind, 'load');
      assert.equal(r.receipt.commit.bulk, bulk, `${n} quads`);
      assert.equal(await ds.count(), BigInt(n));
    } finally {
      await ds.close();
    }
  }
});

test('a compressed buffered load into a nonempty dataset is sized by the codec estimate', async () => {
  // Into a dataset that holds data, the loader estimates the quads of bytes it holds
  // from their length times the codec's expansion, eight for gzip, at 80 bytes a quad,
  // and rebuilds the dataset past its threshold of 250,000 quads, which is 2.5 MB of gzip.
  const limit = (250_000 * 80) / 8;
  const random = (n) => {
    const lines = [];
    for (let i = 0; i < n; i++)
      lines.push(`<urn:r:${i}> <urn:p> "${randomBytes(48).toString('base64')}" .`);
    return lines.join('\n') + '\n';
  };
  for (const [n, bulk] of [
    [10_000, false],
    [60_000, true],
  ]) {
    const bytes = gzipSync(random(n));
    assert.equal(bytes.length > limit, bulk, `${bytes.length} bytes`);
    const ds = Dataset.memory();
    try {
      await ds.add(f.quad(ex('first'), ex('p'), ex('o')));
      const r = await ds.load(bytes, { format: 'nt', compression: 'gzip' });
      assert.equal(r.inserted, BigInt(n));
      assert.equal(r.receipt.commit.kind, 'load');
      assert.equal(r.receipt.commit.bulk, bulk, `${bytes.length} bytes`);
      assert.equal(await ds.count(), BigInt(n + 1));
    } finally {
      await ds.close();
    }
  }
});

test('a buffered or streamed load refuses a document that nests too deeply', async () => {
  // far deeper than the JSON-LD reader's limit, and far below the bulk path's size
  const depth = 100_000;
  const doc = '{"http://example.org/p":'.repeat(depth) + '{}' + '}'.repeat(depth);
  assert.ok(doc.length < 8 << 20);
  const inputs = [
    ['string', () => doc],
    ['bytes', () => new TextEncoder().encode(doc)],
    ['stream', () => Readable.from([doc.slice(0, doc.length >> 1), doc.slice(doc.length >> 1)])],
  ];
  for (const [kind, input] of inputs) {
    // into an empty dataset, where the plan reads the input as a stream, and into one
    // that holds data, where it sizes the bytes
    const ds = Dataset.memory();
    try {
      await assert.rejects(ds.load(input(), { format: 'jsonld' }), RdfSyntaxError, kind);
      assert.equal(await ds.count(), 0n, kind);
      await ds.add(f.quad(ex('first'), ex('p'), ex('o')));
      await assert.rejects(ds.load(input(), { format: 'jsonld' }), RdfSyntaxError, kind);
      assert.equal(await ds.count(), 1n, kind);
    } finally {
      await ds.close();
    }
  }
});

test(
  'a streamed load reports a parser failure while its producer stalls',
  { timeout: 20_000 },
  async () => {
    // One chunk that one push carries whole and that nests deeper than the JSON-LD
    // reader's limit, after which the producer never yields again nor ends. The push
    // succeeds, so the failure is heard while the load waits for the next chunk.
    const prefix = new TextEncoder().encode('{"http://example.org/p":'.repeat(1_000));
    assert.ok(prefix.length < 64 << 10);
    const ds = Dataset.memory();
    try {
      let yielded = false;
      const input = {
        async *[Symbol.asyncIterator]() {
          yielded = true;
          yield prefix;
          await new Promise(() => {});
        },
      };
      // The worker may fail either before push resolves or while the load waits on
      // the stalled next() call; either way the load must reject promptly without hanging.
      await assert.rejects(ds.load(input, { format: 'jsonld' }), RdfSyntaxError);
      assert.ok(yielded, 'the producer yielded the malformed prefix');
      assert.equal(await ds.count(), 0n);
      // the writer is free again
      assert.equal(await ds.add(f.quad(ex('after'), ex('p'), ex('o'))), true);
    } finally {
      await ds.close();
    }
  },
);

test(
  'a streamed load closes a stalled Node stream that its parser refuses',
  { timeout: 20_000 },
  async () => {
    const prefix = '{"http://example.org/p":'.repeat(1_000);
    const ds = Dataset.memory();
    try {
      // a socket-like source that gives a bad prefix and then neither sends nor ends
      const input = new Readable({ read() {} });
      input.push(prefix);
      const closed = once(input, 'close');
      await assert.rejects(ds.load(input, { format: 'jsonld' }), RdfSyntaxError);
      await closed;
      assert.ok(input.destroyed);
      assert.equal(await ds.count(), 0n);
    } finally {
      await ds.close();
    }
  },
);

test(
  'a streamed load answers with its receipt when the worker commits before the input ends',
  { timeout: 20_000 },
  async () => {
    // A Brotli body ends the decoded stream, so the worker commits while the producer has
    // yet to signal its end.
    const n = 100;
    const doc = Array.from(
      { length: n },
      (_, i) => `<http://example.org/s${i}> <http://example.org/p> "${i}" .\n`,
    ).join('');
    const body = brotliCompressSync(Buffer.from(doc));
    const sources = [
      [
        'iterable',
        () => ({
          async *[Symbol.asyncIterator]() {
            yield body;
            await new Promise(() => {});
          },
        }),
      ],
      [
        'node stream',
        () => {
          const input = new Readable({ read() {} });
          input.push(body);
          return input;
        },
      ],
    ];
    for (const [kind, make] of sources) {
      for (const seeded of [false, true]) {
        const ds = Dataset.memory();
        try {
          if (seeded) await ds.add(f.quad(ex('first'), ex('p'), ex('o')));
          const input = make();
          const r = await ds.load(input, { format: 'nt', compression: 'brotli' });
          assert.equal(r.inserted, BigInt(n), kind);
          assert.equal(r.receipt.commit.kind, 'load', kind);
          assert.equal(await ds.count(), BigInt(n + Number(seeded)), kind);
          assert.equal(
            await ds.has(f.quad(ex(`s${n - 1}`), ex('p'), f.literal(String(n - 1)))),
            true,
            kind,
          );
          if (input instanceof Readable) assert.ok(input.destroyed, kind);
          // the writer is free again
          assert.equal(await ds.add(f.quad(ex('after'), ex('p'), ex('o'))), true, kind);
        } finally {
          await ds.close();
        }
      }
    }
  },
);

test(
  'a streamed load aborted within its compression header stops and frees the writer',
  { timeout: 30_000 },
  async () => {
    const ds = Dataset.memory();
    try {
      let round = 0;
      for (const compression of ['gzip', undefined]) {
        // the abort lands as the producer is asked for more, and after the worker has had
        // time to read the byte it was given
        for (const wait of [0, 1, 20]) {
          let pulled;
          const asked = new Promise((r) => (pulled = r));
          const input = {
            async *[Symbol.asyncIterator]() {
              // the first byte of a gzip header
              yield Uint8Array.of(0x1f);
              pulled();
              await new Promise(() => {});
            },
          };
          const controller = new AbortController();
          const loading = ds.load(input, {
            format: 'nt',
            compression,
            signal: controller.signal,
          });
          void loading.catch(() => {});
          await asked;
          if (wait > 0) await sleep(wait);
          const start = performance.now();
          controller.abort(new CancelledError('load stop'));
          await assert.rejects(loading, CancelledError, `${compression} after ${wait} ms`);
          const elapsed = performance.now() - start;
          assert.ok(elapsed < 5_000, `stopped after ${elapsed} ms`);
          // the writer is free again
          assert.equal(await ds.add(f.quad(ex(`after${round++}`), ex('p'), ex('o'))), true);
        }
      }
      assert.equal(await ds.count(), BigInt(round));
    } finally {
      await ds.close();
    }
  },
);

test('graphs() keeps the names a lenient load stored', async (t) => {
  await each(t, async (ds, name) => {
    await ds.clear();
    const r = await ds.load(
      '<http://example.org/s> <http://example.org/p> <http://example.org/o> <relative-name> .\n' +
        '<http://example.org/s> <http://example.org/p> <http://example.org/o> <_:not-blank> .\n' +
        '<http://example.org/s> <http://example.org/p> <http://example.org/o> _:blank .\n',
      { format: 'nq', lenient: true },
    );
    assert.equal(r.inserted, 3n, name);
    const graphs = await ds.graphs();
    const named = graphs
      .filter((g) => g.termType === 'NamedNode')
      .map((g) => g.value)
      .sort();
    assert.deepEqual(named, ['_:not-blank', 'relative-name'], name);
    assert.equal(graphs.filter((g) => g.termType === 'BlankNode').length, 1, name);
    // each name is the one match() gives for its quads
    const matched = new Map();
    for await (const q of ds.match()) matched.set(key(q.graph), q.graph);
    assert.deepEqual(keys(graphs), keys([...matched.values()]), name);
  });
});

test('a large buffered load into an empty dataset takes the bulk path', async () => {
  const ds = Dataset.memory();
  try {
    const lines = [];
    for (let i = 0; i < 140_000; i++)
      lines.push(`<http://example.org/large/subject/${i}> <http://example.org/p> "${i}" .`);
    const text = lines.join('\n') + '\n';
    assert.ok(text.length > 8 << 20);
    const r = await ds.load(text, { format: 'nt' });
    assert.equal(r.inserted, 140_000n);
    assert.equal(r.receipt.committed, true);
    assert.equal(r.receipt.commit.kind, 'load');
    assert.equal(r.receipt.commit.bulk, true);
    assert.equal(await ds.count(), 140_000n);
    // the same text again changes nothing
    const again = await ds.load(text, { format: 'nt' });
    assert.equal(again.inserted, 0n);
    assert.equal(await ds.count(), 140_000n);
  } finally {
    await ds.close();
  }
});

test('tx.removeMatching removes the blank node that tx.match gives', async (t) => {
  await each(t, async (ds, name) => {
    await ds.clear();
    await ds.add(f.quad(f.blankNode('b'), ex('p'), ex('o')));
    const [stored] = await ds.match().toArray();
    await ds.transaction(async (tx) => {
      // the stored node's label, used in an insert, names a new node of the transaction
      await tx.add(f.quad(f.blankNode(stored.subject.value), ex('p'), ex('o')));
      const matched = await tx.match(stored.subject).toArray();
      assert.equal(matched.length, 1, name);
      assert.equal(await tx.removeMatching(stored.subject), 1n, name);
      assert.deepEqual(await tx.match(stored.subject).toArray(), [], name);
    });
    const left = await ds.match().toArray();
    assert.equal(left.length, 1, name);
    assert.notEqual(left[0].subject.value, stored.subject.value, name);
  });
});

/**
 * Run `body` with `Transaction.prototype.removeMatching` reporting each call's native
 * request through `started` once the addon has taken it, as `{ removal, token }`, where
 * `removal` is the addon's promise for the removal and `token` the request's own
 * cancellation. The request has then entered Rust, so a cancellation of its token reaches
 * its scan.
 */
async function watchingRemovals(body) {
  const original = Transaction.prototype.removeMatching;
  let resolve;
  const started = new Promise((r) => (resolve = r));
  Transaction.prototype.removeMatching = function (...args) {
    const handle = this.handle;
    const removeMatching = handle.removeMatching;
    handle.removeMatching = function (...request) {
      handle.removeMatching = removeMatching;
      const removal = removeMatching.apply(handle, request);
      void removal.catch(() => {});
      resolve({ removal, token: request[2] });
      return removal;
    };
    return original.apply(this, args);
  };
  try {
    return await body(started);
  } finally {
    Transaction.prototype.removeMatching = original;
  }
}

const cancelled = (e) => /cancel/i.test(`${e?.code ?? ''} ${e?.message ?? ''}`);

test('an aborted replace stops removing and keeps the dataset', async () => {
  const ds = Dataset.memory();
  try {
    const n = 400_000;
    await ds.load(regular('r', n), { format: 'nt' });
    // the removal of every quad completes when nothing stops it
    await assert.rejects(
      ds.transaction(async (tx) => {
        assert.equal(await tx.removeMatching(), BigInt(n));
        throw new Error('undo');
      }),
      /undo/,
    );
    assert.equal(await ds.count(), BigInt(n));
    // A replace aborted once the addon has taken its removal stops that removal before
    // it completes, rolls back and frees the writer.
    await watchingRemovals(async (started) => {
      const controller = new AbortController();
      const replacing = ds.replace([f.quad(ex('new'), ex('p'), ex('o'))], {
        signal: controller.signal,
      });
      void replacing.catch(() => {});
      const { removal } = await started;
      controller.abort(new Error('stop'));
      // The abort cancels the removal and rolls the transaction back. The removal stops
      // within its scan, or the rollback takes the transaction before the removal reaches
      // it, and in neither case does the removal complete.
      await assert.rejects(removal, (e) => cancelled(e) || /transaction ended/.test(e.message));
      await assert.rejects(replacing, /stop/);
    });
    assert.equal(await ds.count(), BigInt(n));
    assert.equal(await ds.has(f.quad(ex('new'), ex('p'), ex('o'))), false);
    // the writer is free again
    assert.equal(await ds.add(f.quad(ex('after'), ex('p'), ex('o'))), true);
  } finally {
    await ds.close();
  }
});

test('an aborted removal stops while it passes over quads it keeps', async () => {
  // The default graph reads as the union of the named graphs, which hold nothing, so a
  // removal of the default graph reads every stored quad and removes none.
  const ds = Dataset.memory({ unionDefaultGraph: true });
  try {
    const n = 200_000;
    await ds.load(regular('u', n), { format: 'nt' });
    assert.equal(
      (await ds.transaction((tx) => tx.removeMatching(null, null, null, f.defaultGraph()))).value,
      0n,
    );
    await watchingRemovals(async (started) => {
      const controller = new AbortController();
      const removing = ds.transaction(
        (tx) => tx.removeMatching(null, null, null, f.defaultGraph()),
        { signal: controller.signal },
      );
      void removing.catch(() => {});
      const { removal, token } = await started;
      // the removal's own cancellation, which the abort sets first, without the rollback
      // that the abort also starts, so the removal must stop with a cancellation
      token.cancel();
      await assert.rejects(removal, cancelled);
      controller.abort(new Error('stop'));
      await assert.rejects(removing, (e) => cancelled(e) || /stop/.test(e.message));
    });
    assert.equal(await ds.count(), BigInt(n));
    assert.equal(await ds.add(f.quad(ex('after'), ex('p'), ex('o'))), true);
  } finally {
    await ds.close();
  }
});

test('an eager SELECT checks its deadline on every pull', async () => {
  const ds = Dataset.memory();
  try {
    const r = await ds.select('SELECT ?missing WHERE { VALUES ?x { 1 2 3 } }', {
      execution: 'eager',
      batchSize: 1,
      timeout: 200,
    });
    const first = await r.next();
    assert.equal(first.done, false);
    assert.equal(first.value.get('missing'), undefined);
    await sleep(300);
    await assert.rejects(r.toArray(), QueryTimeoutError);
  } finally {
    await ds.close();
  }
});

test('ds.add answers with its commit when close races it', async () => {
  for (let i = 0; i < 20; i++) {
    const ds = Dataset.memory();
    const q = f.quad(ex(`race${i}`), ex('p'), ex('o'));
    const adding = ds.add(q);
    void adding.catch(() => {});
    while (!(await ds.has(q))) await new Promise((resolve) => setImmediate(resolve));
    await ds.close();
    assert.equal(await adding, true, `round ${i}`);
  }
});
