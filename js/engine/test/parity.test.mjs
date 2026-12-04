import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  Bindings,
  Dataset,
  InvalidInputError,
  SparqlSyntaxError,
  configure,
  factory,
} from '../dist/index.js';

const ex = (local) => factory.namedNode(`http://ex.org/${local}`);

test('prepared queries parse once, validate bindings, and execute across forms and snapshots', async () => {
  const ds = Dataset.memory();
  try {
    await ds.load(
      `
      <http://ex.org/alice> <http://ex.org/name> "Alice" ; <http://ex.org/knows> <http://ex.org/bob> .
      <http://ex.org/bob>   <http://ex.org/name> "Bob" .
      `,
      { format: 'turtle' },
    );

    await assert.rejects(() => ds.prepare('SELECT ?s WHERE {'), SparqlSyntaxError);

    const sel = await ds.prepare('SELECT ?name WHERE { ?person <http://ex.org/name> ?name }');
    assert.equal(sel.kind, 'select');
    assert.deepEqual(
      sel.variables.map((v) => v.value),
      ['name'],
    );
    assert(sel.parameters.some((v) => v.value === 'person'));
    assert(sel.parameters.some((v) => v.value === 'name'));

    const r1 = await sel.select({ person: ex('alice') });
    assert.equal(r1.timing.parseMs, 0);
    const rows1 = await r1.toArray();
    assert.equal(rows1.length, 1);
    assert.equal(rows1[0].get('name')?.value, 'Alice');

    // Bindings object accepted too
    const binding = new Bindings([[factory.variable('person'), ex('bob')]]);
    const r2 = await sel.select(binding);
    assert.equal(r2.timing.parseMs, 0);
    const rows2 = await r2.toArray();
    assert.equal(rows2.length, 1);
    assert.equal(rows2[0].get('name')?.value, 'Bob');

    // Unknown variable binding is rejected
    await assert.rejects(() => sel.select({ nonexistent: ex('alice') }), InvalidInputError);

    // Wrong form rejected
    await assert.rejects(() => sel.ask({ person: ex('alice') }), InvalidInputError);

    // Streaming cursor works
    const cur = await sel.cursor({ person: ex('alice') });
    const curRows = await cur.toArray();
    assert.equal(curRows.length, 1);
    assert.equal(curRows[0].get('name')?.value, 'Alice');

    // Sees commits made after prepare()
    await ds.add(factory.quad(ex('carol'), ex('name'), factory.literal('Carol')));
    const r3 = await (await sel.select({ person: ex('carol') })).toArray();
    assert.equal(r3.length, 1);
    assert.equal(r3[0].get('name')?.value, 'Carol');

    // ASK & CONSTRUCT prepared queries
    const askPq = await ds.prepare('ASK { ?s <http://ex.org/knows> ?o }');
    assert.equal(askPq.kind, 'ask');
    assert.equal(await askPq.ask({ s: ex('alice'), o: ex('bob') }), true);
    assert.equal(await askPq.ask({ s: ex('bob'), o: ex('alice') }), false);
    await assert.rejects(() => askPq.cursor({ s: ex('alice') }), InvalidInputError);

    const conPq = await ds.prepare(
      'CONSTRUCT { ?s <http://ex.org/label> ?name } WHERE { ?s <http://ex.org/name> ?name }',
    );
    assert.equal(conPq.kind, 'construct');
    const quads = await (await conPq.construct({ s: ex('alice') })).toArray();
    assert.equal(quads.length, 1);
    assert.equal(quads[0].object.value, 'Alice');

    // Prefixes supplied at prepare time apply across executions
    const prefPq = await ds.prepare('SELECT ?name WHERE { ?s ex:name ?name }', {
      prefixes: { ex: 'http://ex.org/' },
    });
    const prefRows = await (await prefPq.select({ s: ex('bob') })).toArray();
    assert.equal(prefRows[0].get('name')?.value, 'Bob');

    await sel.close();
    await assert.rejects(() => sel.select({ person: ex('alice') }), InvalidInputError);
    await askPq.close();
    await conPq.close();
    await prefPq.close();
  } finally {
    await ds.close();
  }
});

test('onProgress delivers monotonic updates on compact, load, clone and tolerates throwing consumers', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'sparkles-node-progress-'));
  const cloneDir = join(dir, 'clone');
  const dataFile = join(dir, 'data.nt');
  const lines = [];
  for (let i = 0; i < 6000; i++) {
    lines.push(`<http://ex.org/s${i}> <http://ex.org/p> "v${i}" .`);
  }
  await writeFile(dataFile, lines.join('\n') + '\n');

  const ds = await Dataset.open(join(dir, 'db'));
  try {
    // Path load with monotonic progress
    const loadEvents = [];
    const loaded = await ds.loadFiles([dataFile], {
      onProgress(ev) {
        loadEvents.push(ev);
      },
    });
    assert.equal(loaded.inserted, 6000n);
    for (let i = 0; i < loadEvents.length; i++) {
      assert(loadEvents[i].fraction >= 0 && loadEvents[i].fraction <= 1);
      assert.equal(typeof loadEvents[i].message, 'string');
      if (i > 0) assert(loadEvents[i].fraction >= loadEvents[i - 1].fraction);
    }

    // Stream load with throwing consumer must still succeed cleanly
    const streamLoaded = await ds.load('<http://ex.org/extra> <http://ex.org/p> "ok" .\n', {
      format: 'nt',
      onProgress() {
        throw new Error('consumer failed');
      },
    });
    assert.equal(streamLoaded.inserted, 1n);

    // Compact with progress
    const compactEvents = [];
    await ds.compact({
      onProgress(ev) {
        compactEvents.push(ev);
      },
    });
    for (let i = 1; i < compactEvents.length; i++) {
      assert(compactEvents[i].fraction >= compactEvents[i - 1].fraction);
    }

    // Clone to disk with progress
    const cloneEvents = [];
    await ds.cloneTo(cloneDir, {
      onProgress(ev) {
        cloneEvents.push(ev);
      },
    });
    for (let i = 1; i < cloneEvents.length; i++) {
      assert(cloneEvents[i].fraction >= cloneEvents[i - 1].fraction);
    }

    // Non-function onProgress fails eagerly with TypeError
    await assert.rejects(() => ds.compact({ onProgress: 'not-a-fn' }), TypeError);
  } finally {
    await ds.close();
    await rm(dir, { recursive: true, force: true });
  }
});

test('long-held write transaction emits SPARKLES_LONG_TRANSACTION warning when threshold elapses', async () => {
  const warnings = [];
  const onWarning = (w) => warnings.push(w);
  process.on('warning', onWarning);
  configure({ longTransactionWarningMs: 40 });
  const ds = Dataset.memory();
  try {
    const tx = await ds.beginTransaction();
    await new Promise((r) => setTimeout(r, 90));
    await tx.rollback();
    assert(
      warnings.some((w) => w.code === 'SPARKLES_LONG_TRANSACTION'),
      'expected SPARKLES_LONG_TRANSACTION warning',
    );
  } finally {
    configure({ longTransactionWarningMs: 30_000 });
    process.off('warning', onWarning);
    await ds.close();
  }
});
