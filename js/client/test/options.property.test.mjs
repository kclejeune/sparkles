// Properties of the options, batches and previews of the client. The seed is fixed, and
// `PBT_SEED`, `PBT_MAX_RUNS` and `PBT_REPLAY` change it.

import assert from 'node:assert/strict';
import test from 'node:test';
import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';
import {
  InvalidInputError,
  RdfSyntaxError,
  SparklesClient,
  UnsupportedError,
  factory,
} from '../dist/index.js';
import { previewMediaType, readUpdatePreview } from '../dist/preview.js';

const options = { seed: 20261227, failureDir: 'none', maxRuns: 300, timeout: 120_000 };
const REPORT = {
  dataset: 'wiki',
  datasetId: 'id',
  dryRun: true,
  committed: false,
  wouldCommit: true,
  outcome: 'commit',
  head: 7,
  commit: {
    seq: 8,
    parent: 7,
    kind: 'update',
    ref: 'commit:8',
    generation: 'gen-0000',
    bulk: false,
    inserted: 2,
  },
  graphs: [{ graph: null, inserted: 2, deleted: 0 }],
  storage: { status: 'fits', limit: 100, used: 10, projected: 12 },
  changes: {
    total: 2,
    limit: 1,
    truncated: true,
    quads: [{ op: '+', graph: null, subject: '<urn:s>', predicate: '<urn:p>', object: '"o"' }],
  },
};
const PREVIEW_HEADERS = { 'Sparkles-Dry-Run': 'true', 'Sparkles-Dry-Run-Outcome': 'commit' };
const DISCOVERY = {
  paths: { '/{ds}/update': { post: { requestBody: { content: { [previewMediaType]: {} } } } } },
};

// ---------------------------------------------------------------- options after the call ----

const UPDATE = 'INSERT DATA { <urn:s> <urn:p> 1 }';
const read = {
  timeout: 60_000,
  baseIri: 'urn:base',
  prefixes: { a: 'urn:a:' },
  maxRows: 5,
  noCache: true,
  aggregateErrors: 'jena',
};
const write = { timeout: 60_000, baseIri: 'urn:base', prefixes: { a: 'urn:a:' }, message: 'm' };
const G = factory.namedNode('urn:g');
/** Each call with options that it takes. */
const CALLS = {
  ask: [(ds, o) => ds.ask('ASK {}', o), { ...read, defaultGraph: ['urn:g'], at: new Date(0) }],
  askAuto: [
    (ds, o) => ds.ask('ASK {}', o),
    { inference: { mode: 'demand', profile: 'rdfs' }, namedGraphs: ['urn:g'], at: 3 },
  ],
  explain: [
    (ds, o) => ds.explain('ASK {}', o),
    { timeout: 60_000, prefixes: { a: 'urn:a:' }, at: 4n, noCache: false },
  ],
  update: [(ds, o) => ds.update(UPDATE, o), write],
  batch: [(ds, o) => ds.batch([UPDATE, UPDATE], o), { ...write, maxRequestBytes: 1000 }],
  previewUpdate: [(ds, o) => ds.previewUpdate(UPDATE, o), { ...write, changes: 3 }],
  put: [
    (ds, o) => ds.graphs.put(G, '', o),
    { timeout: 60_000, message: 'm', contentType: 'text/turtle', ifMatch: '"1"' },
  ],
  post: [(ds, o) => ds.graphs.post(G, '', o), { message: 'm', contentType: 'text/turtle' }],
  delete: [(ds, o) => ds.graphs.delete(G, o), { timeout: 60_000, message: 'm' }],
  get: [async (ds, o) => (await ds.graphs.get(G, o)).text(), { timeout: 60_000, at: 'snapshot:a' }],
  commits: [(ds, o) => ds.commits(o), { timeout: 60_000, limit: 5, after: 3 }],
  setting: [(ds, o) => ds.settings.aggregateErrors.get(o), { timeout: 60_000 }],
  request: [
    async (_ds, o, client) => (await client.request('/api/v1/server/live', o, true)).text(),
    { method: 'POST', headers: { accept: 'text/plain' }, body: 'body' },
  ],
};

/** A server that is busy for the first request of each path, so that a safe read asks again. */
function recorder() {
  const requests = [];
  const seen = new Set();
  const fetch = async (request) => {
    const url = new URL(request.url);
    requests.push([
      request.method,
      url.pathname + url.search,
      [...request.headers],
      await request.clone().text(),
    ]);
    const safe = !/\/(update|data)$/.test(url.pathname) || request.method === 'GET';
    if (safe && url.pathname !== '/api/v1/openapi.json' && !seen.has(url.pathname)) {
      seen.add(url.pathname);
      return new Response(null, { status: 503, headers: { 'retry-after': '0' } });
    }
    if (url.pathname === '/api/v1/openapi.json') return Response.json(DISCOVERY);
    if (request.headers.get('content-type') === previewMediaType)
      return Response.json(REPORT, { headers: PREVIEW_HEADERS });
    if (url.pathname.endsWith('/sparql'))
      return Response.json(
        { head: {}, boolean: true },
        { headers: { 'content-type': 'application/sparql-results+json' } },
      );
    if (url.pathname.endsWith('/sparql/plan')) return Response.json({ algebra: '', plan: {} });
    if (url.pathname.endsWith('/commits'))
      return Response.json({ head: 1, firstRetained: 0, commits: [], next: null });
    if (url.pathname.endsWith('/settings/aggregate-errors')) return Response.json({ mode: 'jena' });
    if (url.pathname.startsWith('/api/v1/server/')) return new Response('pong');
    if (request.method === 'GET') return new Response('');
    return Response.json({
      datasetId: 'id',
      committed: true,
      commit: { seq: 1, kind: 'update', inserted: 1, deleted: 0 },
    });
  };
  return { fetch, requests };
}

const outcome = (promise) =>
  promise.then(
    (value) => ({ value }),
    (error) => ({ error: `${error.name}: ${error.message}` }),
  );
const copy = (value) => {
  if (value instanceof Date) return new Date(value);
  if (Array.isArray(value)) return value.map(copy);
  if (value && Object.getPrototypeOf(value) === Object.prototype)
    return Object.fromEntries(Object.entries(value).map(([key, part]) => [key, copy(part)]));
  return value;
};
/** Change a caller's object in place, and what it holds with it. */
function spoil(object, how) {
  for (const [key, value] of Object.entries(object)) {
    if (how === 'delete') delete object[key];
    else if (value instanceof Date) value.setTime(1e12);
    else if (Array.isArray(value)) value.push('urn:spoiled');
    else if (value && typeof value === 'object') spoil(value, how);
    else object[key] = typeof value === 'number' ? 1 : 'urn:spoiled';
  }
  if (how === 'abort') object.signal = AbortSignal.abort(new Error('spoiled'));
}

async function call(name, signals, after) {
  const { fetch, requests } = recorder();
  const client = new SparklesClient('http://example.test', { fetch });
  const [invoke, defaults] = CALLS[name];
  const given = copy(defaults);
  if (signals) given.signal = new AbortController().signal;
  const result = outcome(invoke(client.dataset('wiki'), given, client));
  if (after) {
    for (let i = 0; i < after.steps; i++) await null;
    spoil(given, after.how);
  }
  return { ...(await result), requests };
}

propTest(
  'a change to the options after a call reaches neither its requests nor its result',
  options,
  property(
    gen.constantFrom(...Object.keys(CALLS)),
    gen.bool(),
    gen.record({
      how: gen.constantFrom('replace', 'delete', 'abort'),
      steps: gen.int({ min: 0, max: 40 }),
    }),
    async (name, signals, after) => {
      const untouched = await call(name, signals);
      assert.equal(untouched.error, undefined);
      assert.deepEqual(await call(name, signals, after), untouched);
    },
  ),
);

// ------------------------------------------------------------------------------- batches ----

const operation = gen.constantFrom(
  'INSERT DATA { <urn:s> <urn:p> 1 }',
  'DELETE WHERE { ?s ?p ?o }',
  "INSERT DATA { <urn:s;x> <urn:p#y> \";\" , '''a;\"b\n''' }",
  'CLEAR SILENT GRAPH <urn:g>',
  'DELETE { ?s ?p ?o } WHERE { ?s ?p ?o FILTER(?o < 3 && ?o > 1) }',
);
const valid = gen.tuple(
  gen.constantFrom('', ' ', '# a ; comment\n'),
  operation,
  gen.constantFrom('', ';', ' ; ', '\n# done', ' ; # done;'),
);
const broken = gen.constantFrom(
  '',
  '   ',
  '# only a comment',
  'SELECT * {}',
  'INSERT DATA { <urn:s> <urn:p> "open }',
  'INSERT DATA { <urn:s> <urn:p> 1 ',
  'CLEAR ALL ; CLEAR ALL',
  'INSERT DATA { } }',
);

propTest(
  'a batch sends every statement once and in order, or names the first that is wrong',
  options,
  property(
    gen.array(
      gen.frequency([
        [9, gen.record({ parts: valid })],
        [1, gen.record({ broken })],
      ]),
      { minLength: 1, maxLength: 8 },
    ),
    gen.constantFrom(200, 413, 422, 503),
    async (statements, status, cx) => {
      const bodies = [];
      const ds = new SparklesClient('http://example.test', {
        fetch: async (request) => {
          bodies.push(await request.text());
          if (status === 200) return new Response(null, { status: 204 });
          return Response.json({ error: 'refused' }, { status });
        },
      }).dataset('wiki');
      const texts = statements.map((s) => s.broken ?? s.parts.join(''));
      const wrong = statements.findIndex((s) => s.broken !== undefined);
      const collected = (batch) => texts.forEach((text) => batch.update(text));
      const promise = ds.batch(texts.length % 2 ? texts : collected);
      if (wrong >= 0) {
        cx.collect('a wrong statement');
        await assert.rejects(promise, (error) => {
          assert(error instanceof InvalidInputError, `${error}`);
          assert.equal(error.details.statement, wrong + 1);
          return true;
        });
        assert.deepEqual(bodies, [], 'a part of the batch was sent');
        return;
      }
      if (status === 200) assert.equal((await promise).countsReported, false);
      else
        await assert.rejects(promise, (error) => {
          assert.equal(error.details.status, status);
          if (status === 413) assert.equal(error.details.statements, texts.length);
          return true;
        });
      assert.equal(bodies.length, 1);
      // what is left between the operations is separators, white space and comments
      let rest = bodies[0];
      for (const [i, { parts }] of statements.entries()) {
        const at = rest.indexOf(parts[1]);
        assert(at >= 0, 'a statement is missing');
        const between = rest.slice(0, at).replace(/#[^\n]*/g, '');
        assert.equal(between.replace(/\s/g, ''), i ? ';' : '');
        rest = rest.slice(at + parts[1].length);
      }
      assert.match(rest.replace(/#[^\n]*/g, ''), /^\s*$/);
    },
  ).cover('a wrong statement', 10),
);

// ------------------------------------------------------------------------------ previews ----

/** The path of every value in a report. */
function* paths(value, path = []) {
  if (path.length) yield path;
  if (value && typeof value === 'object')
    for (const key of Object.keys(value)) yield* paths(value[key], [...path, key]);
}
const PATHS = [...paths(REPORT)];
const values = gen.constantFrom(undefined, null, -1, 1.5, 3, 2 ** 53, '', 'x', true, [], {}, [
  null,
]);

propTest(
  'a preview report with a changed field is refused or still describes itself',
  { ...options, maxRuns: 1000 },
  property(gen.constantFrom(...PATHS), values, async (path, value, cx) => {
    const body = structuredClone(REPORT);
    const owner = path.slice(0, -1).reduce((part, key) => part[key], body);
    owner[path.at(-1)] = value;
    let preview;
    try {
      preview = await readUpdatePreview(Response.json(body, { headers: PREVIEW_HEADERS }));
    } catch (error) {
      assert(error instanceof RdfSyntaxError || error instanceof InvalidInputError, `${error}`);
      cx.collect('refused');
      return;
    }
    cx.collect('accepted');
    assert.equal(preview.dryRun, true);
    assert.equal(preview.committed, false);
    assert.equal(preview.outcome, 'commit');
    assert.equal(preview.head, BigInt(body.head));
    assert.equal(preview.commit.seq, BigInt(body.commit.seq));
    for (const [i, graph] of preview.graphs.entries())
      assert.equal(graph.inserted, BigInt(body.graphs[i].inserted));
    if (preview.changes) {
      const { total, truncated, quads, limit } = preview.changes;
      assert.equal(truncated, total > BigInt(quads.length));
      assert(quads.length <= limit);
    }
    const { limit } = preview.quotaBytes.storage;
    assert.equal(limit, body.storage.limit === undefined ? undefined : BigInt(body.storage.limit));
  })
    .cover('refused', 20)
    .cover('accepted', 1),
);
