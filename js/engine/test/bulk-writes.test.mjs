// The one-call paths of whole-dataset and pattern writes, single-quad writes, named graph
// listing, in-memory loads and result draining, each checked against what the general
// paths answer, in memory and on disk.
import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { once } from 'node:events';
import { Readable } from 'node:stream';
import {
  ConflictError,
  Dataset,
  InvalidInputError,
  PermissionDeniedError,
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
