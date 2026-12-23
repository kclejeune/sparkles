import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  Bindings,
  BudgetExceededError,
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

    for (const name of ['?person', '$person']) {
      const result = await sel.select({ [name]: ex('bob') }, { execution: 'streaming' });
      assert.deepEqual(
        (await result.toArray()).map((row) => row.get('name').value),
        ['Bob'],
      );
    }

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

    // Prefixes and baseIri supplied at prepare time apply identically in eager & streaming modes
    const prefPq = await ds.prepare('SELECT ?name WHERE { ?s ex:name ?name }', {
      prefixes: { ex: 'http://ex.org/' },
    });
    const prefRows = await (await prefPq.select({ s: ex('bob') })).toArray();
    assert.equal(prefRows[0].get('name')?.value, 'Bob');
    const prefStream = await prefPq.select({ s: ex('bob') }, { execution: 'streaming' });
    assert.equal(prefStream.timing.parseMs, 0);
    const prefStreamRows = await prefStream.toArray();
    assert.equal(prefStreamRows[0].get('name')?.value, 'Bob');
    await assert.rejects(
      () => prefPq.select({ s: ex('bob') }, { prefixes: { ex: 'http://other.org/' } }),
      InvalidInputError,
    );
    await assert.rejects(
      () => prefPq.select({ s: ex('bob') }, { baseIri: 'http://other.org/' }),
      InvalidInputError,
    );

    // Unicode variables, ?where/?from, and subquery SELECT * projection (P1 #1)
    const uniPq = await ds.prepare('SELECT ?é WHERE { ?é <http://ex.org/name> ?o . }');
    assert.deepEqual(
      uniPq.variables.map((v) => v.value),
      ['é'],
    );
    const uniRows = await (await uniPq.select({ é: ex('alice') })).toArray();
    assert.equal(uniRows.length, 1);
    assert.equal(uniRows[0].get('é')?.value, 'http://ex.org/alice');

    const kwPq = await ds.prepare(
      'SELECT ?where ?from WHERE { ?where <http://ex.org/name> ?from }',
    );
    assert.deepEqual(
      kwPq.variables.map((v) => v.value),
      ['where', 'from'],
    );

    const subPq = await ds.prepare(
      'SELECT * WHERE { { SELECT ?x WHERE { ?x <http://ex.org/name> ?hidden } } }',
    );
    assert.deepEqual(
      subPq.variables.map((v) => v.value),
      ['x'],
    );

    // Parameters used only inside < and <= comparisons must be recognized and bindable
    await ds.load(
      '<http://ex.org/n1> <http://ex.org/score> 10 .\n<http://ex.org/n2> <http://ex.org/score> 20 .\n',
      { format: 'ttl' },
    );
    const ltPq = await ds.prepare(
      'SELECT ?s WHERE { ?s <http://ex.org/score> ?v FILTER(?v < ?ceiling) }',
    );
    assert(ltPq.parameters.some((p) => p.value === 'ceiling'));
    const ltRows = await (
      await ltPq.select({
        ceiling: factory.literal(
          '15',
          factory.namedNode('http://www.w3.org/2001/XMLSchema#integer'),
        ),
      })
    ).toArray();
    assert.deepEqual(
      ltRows.map((r) => r.get('s').value),
      ['http://ex.org/n1'],
    );

    const lePq = await ds.prepare(
      'SELECT ?s WHERE { ?s <http://ex.org/score> ?v FILTER(?v <= ?ceiling) }',
    );
    assert(lePq.parameters.some((p) => p.value === 'ceiling'));
    const leRows = await (
      await lePq.select({
        ceiling: factory.literal(
          '20',
          factory.namedNode('http://www.w3.org/2001/XMLSchema#integer'),
        ),
      })
    ).toArray();
    assert.deepEqual(leRows.map((r) => r.get('s').value).sort(), [
      'http://ex.org/n1',
      'http://ex.org/n2',
    ]);

    // Valid IRIs containing Unicode whitespace (U+00A0) stay opaque through `>`
    const nbspAsk = await ds.prepare('BASE <http://example.org/a\u00a0b/> ASK { ?s <p> ?v }');
    assert.equal(nbspAsk.kind, 'ask');
    assert.equal(await nbspAsk.ask(), false);

    const nbspSel = await ds.prepare(
      'SELECT ?s WHERE { ?s <http://example.org/p\u00a0?ghost)> ?v }',
    );
    assert.equal(nbspSel.kind, 'select');
    assert.deepEqual(
      nbspSel.variables.map((v) => v.value),
      ['s'],
    );
    assert.equal(
      nbspSel.parameters.some((p) => p.value === 'ghost'),
      false,
    );

    await sel.close();
    await assert.rejects(() => sel.select({ person: ex('alice') }), InvalidInputError);
    await askPq.close();
    await conPq.close();
    await prefPq.close();
    await uniPq.close();
    await kwPq.close();
    await subPq.close();
    await ltPq.close();
    await lePq.close();
    await nbspAsk.close();
    await nbspSel.close();
  } finally {
    await ds.close();
  }
});

test('prepared queries preserve Auto streaming and strict allowMaterialization policy', async () => {
  const ds = Dataset.memory();
  try {
    const lines = [];
    for (let i = 0; i < 5000; i++) {
      lines.push(`<http://ex.org/s${i}> <http://ex.org/p> "${i}" .`);
    }
    await ds.load(lines.join('\n') + '\n', { format: 'nt' });
    await ds.compact();

    // Large prepared SELECT in Auto mode streams (size === undefined) just like Dataset.select
    const scanPq = await ds.prepare('SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o }');
    const ordinary = await ds.select('SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o }');
    const prepared = await scanPq.select();
    assert.equal(prepared.timing.parseMs, 0);
    assert.equal(prepared.size, ordinary.size);
    assert.equal(prepared.size, undefined);
    assert.equal((await prepared.toArray()).length, 5000);
    await ordinary.close();

    // Explicit eager mode reuses the parsed AST (parseMs === 0) and knows exact size
    const eager = await scanPq.select(undefined, { execution: 'eager' });
    assert.equal(eager.size, 5000);
    assert.equal(eager.timing.parseMs, 0);
    await eager.close();
    await scanPq.close();

    // A small Auto prepared SELECT streams as Dataset.select does, with the same statistics
    const smallQuery = 'SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o } LIMIT 5';
    const smallPq = await ds.prepare(smallQuery);
    const ordinarySmall = await ds.select(smallQuery);
    const autoDefault = await smallPq.select();
    assert.equal(autoDefault.size, undefined);
    assert.equal(autoDefault.size, ordinarySmall.size);
    assert.equal((await ordinarySmall.toArray()).length, 5);
    assert.equal((await autoDefault.toArray()).length, 5);
    // a drained cursor keeps its final statistics
    const ordinarySmallStats = await ordinarySmall.stats();
    const autoSmallStats = await autoDefault.stats();
    assert.deepEqual(Object.keys(autoSmallStats).sort(), Object.keys(ordinarySmallStats).sort());
    assert.equal(autoSmallStats.sentRows, 5);
    assert.equal(autoSmallStats.stats.status, 'complete');
    assert.equal(autoSmallStats.stats.rowsProduced, ordinarySmallStats.stats.rowsProduced);
    assert.notEqual(autoSmallStats.stats.memPeakBytes, undefined);
    assert.notEqual(autoSmallStats.stats.rowsProduced, undefined);
    await ordinarySmall.close();
    await autoDefault.close();

    // Auto + allowMaterialization: false routes even a small query through strict cursor admission
    const ordinaryStrict = await ds.select(smallQuery, { allowMaterialization: false });
    const preparedStrict = await smallPq.select(undefined, { allowMaterialization: false });
    assert.equal(preparedStrict.size, ordinaryStrict.size);
    assert.equal(preparedStrict.size, undefined);
    assert.equal((await preparedStrict.toArray()).length, 5);
    await ordinaryStrict.close();
    await smallPq.close();
  } finally {
    await ds.close();
  }
});

for (const stop of ['abort', 'close']) {
  test(`compact resolves when final progress triggers ${stop}`, async () => {
    const dir = await mkdtemp(join(tmpdir(), 'sparkles-node-compact-'));
    const ds = await Dataset.open(dir);
    const controller = new AbortController();
    let closing;
    let completions = 0;
    try {
      await ds.update('INSERT DATA { <urn:s> <urn:p> 1 }');
      await ds.compact({
        signal: controller.signal,
        onProgress({ fraction }) {
          if (fraction !== 1) return;
          completions++;
          if (stop === 'abort') controller.abort();
          else closing = ds.close();
        },
      });
      assert.equal(completions, 1);
      assert.ok(stop === 'abort' ? controller.signal.aborted : closing);
    } finally {
      await (closing ?? ds.close());
      await rm(dir, { recursive: true, force: true });
    }
  });
}

test('onProgress delivers final completion update and tolerates throwing or rejecting consumers', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'sparkles-node-progress-'));
  const cloneDir = join(dir, 'clone');
  const dataFile = join(dir, 'data.nt');
  const lines = [];
  for (let i = 0; i < 6000; i++) {
    lines.push(`<http://ex.org/s${i}> <http://ex.org/p> "v${i}" .`);
  }
  await writeFile(dataFile, lines.join('\n') + '\n');

  const unhandled = [];
  const onUnhandled = (reason) => unhandled.push(reason);
  process.on('unhandledRejection', onUnhandled);

  const ds = await Dataset.open(join(dir, 'db'));
  try {
    // Path load guarantees monotonic progress including final 1.0 before promise settles
    const loadEvents = [];
    const loaded = await ds.loadFiles([dataFile], {
      onProgress(ev) {
        loadEvents.push(ev);
      },
    });
    assert.equal(loaded.inserted, 6000n);
    assert(loadEvents.length >= 1, 'expected at least final progress event on loadFiles');
    assert.equal(loadEvents[loadEvents.length - 1].fraction, 1);
    for (let i = 0; i < loadEvents.length; i++) {
      assert(loadEvents[i].fraction >= 0 && loadEvents[i].fraction <= 1);
      assert.equal(typeof loadEvents[i].message, 'string');
      if (i > 0) assert(loadEvents[i].fraction >= loadEvents[i - 1].fraction);
    }

    // Stream load delivers final 1.0 before settling, even on a tiny 1-triple payload
    const streamEvents = [];
    const streamOk = await ds.load('<http://ex.org/tiny> <http://ex.org/p> "ok" .\n', {
      format: 'nt',
      onProgress(ev) {
        streamEvents.push(ev);
      },
    });
    assert.equal(streamOk.inserted, 1n);
    assert(streamEvents.length >= 1, 'expected progress event on short stream load');
    assert.equal(streamEvents[streamEvents.length - 1].fraction, 1);

    // Sync-throwing and async-rejecting progress consumers must not fail op or leak unhandledRejection
    const streamLoaded = await ds.load('<http://ex.org/extra> <http://ex.org/p> "ok" .\n', {
      format: 'nt',
      onProgress() {
        throw new Error('consumer failed');
      },
    });
    assert.equal(streamLoaded.inserted, 1n);

    await ds.load('<http://ex.org/async_err> <http://ex.org/p> "ok" .\n', {
      format: 'nt',
      async onProgress() {
        throw new Error('async consumer failed');
      },
    });
    await new Promise((r) => setImmediate(r));
    assert.equal(
      unhandled.length,
      0,
      'rejected async onProgress must not escape as unhandledRejection',
    );

    // Compact delivers final 1.0 before settling
    const compactEvents = [];
    await ds.compact({
      onProgress(ev) {
        compactEvents.push(ev);
      },
    });
    assert(compactEvents.length >= 1, 'expected progress event on compact');
    assert.equal(compactEvents[compactEvents.length - 1].fraction, 1);
    assert.equal(compactEvents.filter((event) => event.fraction === 1).length, 1);
    assert.ok(
      compactEvents.every((event, i) => i === 0 || event.fraction >= compactEvents[i - 1].fraction),
    );
    const refused = [];
    await assert.rejects(
      ds.compact({
        maxMemoryBytes: 1,
        onProgress: (event) => refused.push(event.fraction),
      }),
      BudgetExceededError,
    );
    const controller = new AbortController();
    controller.abort();
    await assert.rejects(
      ds.compact({
        signal: controller.signal,
        onProgress: (event) => refused.push(event.fraction),
      }),
    );
    await new Promise((resolve) => setImmediate(resolve));
    assert.ok(!refused.includes(1));

    // Clone to disk delivers final 1.0 before settling
    const cloneEvents = [];
    await ds.cloneTo(cloneDir, {
      onProgress(ev) {
        cloneEvents.push(ev);
      },
    });
    assert(cloneEvents.length >= 1, 'expected progress event on cloneTo');
    assert.equal(cloneEvents[cloneEvents.length - 1].fraction, 1);
    for (let i = 1; i < cloneEvents.length; i++) {
      assert(cloneEvents[i].fraction >= cloneEvents[i - 1].fraction);
    }

    // Non-function onProgress fails eagerly with TypeError
    await assert.rejects(() => ds.compact({ onProgress: 'not-a-fn' }), TypeError);
  } finally {
    process.off('unhandledRejection', onUnhandled);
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

test('invalid derived limits cannot silently inherit the dataset setting', async () => {
  const ds = Dataset.memory();
  try {
    await ds.reasoning.setQuerySetting({
      default: 'demand',
      profile: 'rdfs',
      budget: { maxDerived: 10 },
    });
    for (const maxDerived of [NaN, Infinity, -Infinity, 1.5, 0, 2 ** 53, null]) {
      const options = { inference: { maxDerived } };
      await assert.rejects(async () => ds.ask('ASK {}', options), InvalidInputError);
      await assert.rejects(async () => ds.explain('ASK {}', options), InvalidInputError);
    }
    assert.equal(await ds.ask('ASK {}', { inference: {} }), true);
  } finally {
    await ds.close();
  }
});

test('query settings and inference overrides follow the execution snapshot', async () => {
  const path = await mkdtemp(join(tmpdir(), 'sparkles-policy-'));
  const query = 'SELECT ?x { ?x a <urn:Person> } ORDER BY ?x';
  const policy = {
    default: 'demand',
    profile: 'rdfs-simple',
    budget: { maxDerived: 100, maxUnion: 64 },
    stale: 'derive',
  };
  let ds = await Dataset.open(path);
  try {
    await ds.update(`INSERT DATA {
      <urn:Student> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Person> .
      <urn:a> a <urn:Student> . <urn:b> a <urn:Person> .
    }`);
    const prepared = await ds.prepare(query);
    await ds.queries.put('people', { query });
    const check = async (expected, options = {}) => {
      const rows = async (result) => (await (await result).toArray()).map((r) => r.get('x').value);
      for (const execution of ['eager', 'streaming', 'auto']) {
        const opts = { ...options, execution, batchSize: 1 };
        assert.deepEqual(await rows(ds.select(query, opts)), expected);
        assert.deepEqual(await rows(prepared.select(undefined, opts)), expected);
      }
      assert.deepEqual(await rows(ds.queries.run('people', {}, options)), expected);
    };
    assert.equal(await ds.reasoning.querySetting(), null);
    await check(['urn:b']);
    await ds.reasoning.run({ profile: 'rdfs-simple' });
    const at = (await ds.history.commit()).seq;
    await check(['urn:a', 'urn:b']);
    await check(['urn:b'], { includeInferred: false });
    await ds.update('INSERT DATA { <urn:c> a <urn:Student> }');
    await ds.reasoning.rdfs.set('default');
    await check(['urn:a', 'urn:b', 'urn:c']);
    await check(['urn:a', 'urn:b', 'urn:c'], { at: null, includeInferred: null });
    await check(['urn:b'], { includeInferred: false });
    await check(['urn:a', 'urn:b'], { at });
    await check(['urn:b'], { at, includeInferred: false });
    await ds.reasoning.setQuerySetting({ default: 'false' });
    await check(['urn:b']);
    await check(['urn:a', 'urn:b'], { at, includeInferred: true });
    await ds.reasoning.rdfs.reset();
    await ds.reasoning.setQuerySetting(policy);
    assert.deepEqual(await ds.reasoning.querySetting(), policy);
    await check(['urn:a', 'urn:b', 'urn:c']);
    await check(['urn:b'], { includeInferred: false });
    await check(['urn:a', 'urn:b'], { at });
    for (const bad of [{ default: 'invalid' }, { budget: { maxDerived: 0 } }, { typo: 1 }]) {
      await assert.rejects(ds.reasoning.setQuerySetting(bad), InvalidInputError);
    }
    assert.deepEqual(await ds.reasoning.querySetting(), policy);
    await prepared.close();
    await ds.close();
    ds = await Dataset.open(path);
    assert.deepEqual(await ds.reasoning.querySetting(), policy);
    await ds.reasoning.setQuerySetting(null);
    assert.equal(await ds.reasoning.querySetting(), null);
  } finally {
    await ds.close();
    await rm(path, { recursive: true, force: true });
  }
});

test('transaction inference uses private changes and refuses committed view reads', async () => {
  const ds = Dataset.memory();
  try {
    await ds.update(`INSERT DATA {
      <urn:Student> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Person> .
      <urn:a> a <urn:Student> .
    }`);
    await ds.reasoning.run({ profile: 'rdfs-simple' });
    await ds.reasoning.setQuerySetting({ default: 'auto', profile: 'rdfs-simple' });
    await ds.transaction(async (tx) => {
      await tx.update('INSERT DATA { <urn:b> a <urn:Student> }');
      const query = 'ASK { <urn:b> a <urn:Person> }';
      assert.equal(await tx.ask(query), true);
      assert.equal(await tx.ask(query, { at: null, includeInferred: null }), true);
      assert.equal(await tx.ask(query, { includeInferred: false }), false);
      assert.equal(
        await tx.ask('ASK { <urn:a> a <urn:Person> }', { includeInferred: false }),
        false,
      );
      await assert.rejects(tx.ask(query, { at: 'head' }), InvalidInputError);
      await assert.rejects(
        tx.select(
          'PREFIX view: <urn:x-sparkles:view#> SELECT ?x { SERVICE view:read { [] view:name "people" ; view:bind ?x } }',
          { includeInferred: false },
        ),
        /view/i,
      );
    });
  } finally {
    await ds.close();
  }
});

test('asserted union reads exclude only the inferred graph at the selected commit', async () => {
  const path = await mkdtemp(join(tmpdir(), 'sparkles-union-'));
  const ds = await Dataset.open(path);
  try {
    const query = 'SELECT ?x { ?x a <urn:Person> } ORDER BY ?x';
    await ds.update(`INSERT DATA {
      <urn:Student> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Person> .
      <urn:a> a <urn:Student> .
      GRAPH <urn:people> { <urn:b> a <urn:Person> }
    }`);
    await ds.reasoning.run({ profile: 'rdfs-simple' });
    const at = (await ds.history.commit()).seq;
    await ds.update('INSERT DATA { GRAPH <urn:other> { <urn:c> a <urn:Person> } }');
    const prepared = await ds.prepare(query);
    await ds.queries.put('people', { query });
    const rows = async (result) => (await (await result).toArray()).map((r) => r.get('x').value);
    assert.deepEqual(await rows(ds.select(query)), ['urn:a']);
    for (const execution of ['eager', 'streaming', 'auto']) {
      for (const [history, expected] of [
        [{}, ['urn:b', 'urn:c']],
        [{ at }, ['urn:b']],
      ]) {
        const opts = { ...history, execution, unionDefaultGraph: true, includeInferred: false };
        assert.deepEqual(await rows(ds.select(query, opts)), expected);
        assert.deepEqual(await rows(prepared.select(undefined, opts)), expected);
        assert.deepEqual(await rows(ds.queries.run('people', {}, opts)), expected);
      }
    }
    await prepared.close();
  } finally {
    await ds.close();
    await rm(path, { recursive: true, force: true });
  }
});
