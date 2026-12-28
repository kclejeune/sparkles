import test from 'node:test';
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import {
  SparklesClient,
  factory,
  CancelledError,
  BudgetExceededError,
  QueryTimeoutError,
  RdfSyntaxError,
  UnsupportedError,
  InvalidInputError,
  WriteRejectedError,
  ConflictError,
  BusyError,
  SparklesError,
} from '../dist/index.js';

const jsonHeaders = { 'content-type': 'application/sparql-results+json' };
const ask = () => Response.json({ head: {}, boolean: true }, { headers: jsonHeaders });
const binding = { s: { type: 'uri', value: 'urn:s' } };
test('remote dry runs reject updates, batches and graph writes before dispatch', async () => {
  let calls = 0;
  const fetch = async () => {
    calls++;
    return new Response(null, { status: 204 });
  };
  const endpoints = [
    dataset(fetch),
    SparklesClient.endpoint('http://example.test/query', {
      fetch,
      updateUrl: 'http://example.test/update',
      graphStoreUrl: 'http://example.test/data',
    }),
  ];
  for (const ds of endpoints)
    for (const dryRun of [true, { changes: 10 }]) {
      const options = { dryRun };
      await assert.rejects(ds.update('INSERT DATA {<urn:s> <urn:p> 1}', options), UnsupportedError);
      await assert.rejects(
        ds.batch(() => assert.fail('Unsupported batch must not invoke its callback'), options),
        UnsupportedError,
      );
      await assert.rejects(
        ds.graphs.put(undefined, '<urn:s> <urn:p> 1 .', options),
        UnsupportedError,
      );
      await assert.rejects(
        ds.graphs.post(undefined, '<urn:s> <urn:p> 1 .', options),
        UnsupportedError,
      );
      await assert.rejects(ds.graphs.delete(undefined, options), UnsupportedError);
    }
  assert.equal(calls, 0);
  await endpoints[0].update('INSERT DATA {}', { dryRun: false });
  assert.equal(calls, 1);
});
function stream(text, { chunk = 1, hang = false } = {}) {
  const bytes = typeof text === 'string' ? new TextEncoder().encode(text) : text;
  let at = 0,
    cancels = 0;
  const body = new ReadableStream({
    pull(c) {
      if (at < bytes.length) {
        c.enqueue(bytes.slice(at, (at += chunk)));
      } else if (!hang) c.close();
    },
    cancel() {
      cancels++;
    },
  });
  return {
    body,
    get cancels() {
      return cancels;
    },
  };
}
function dataset(fetch, options = {}) {
  return new SparklesClient('http://example.test', { fetch, ...options }).dataset('wiki', 'work');
}
async function consumed(text) {
  const ds = dataset(async () => new Response(text, { headers: jsonHeaders }));
  const result = await ds.query('SELECT * WHERE {}');
  if (result.type === 'bindings') await result.toArray();
  return result;
}

test('plain endpoint preserves existing parameters and adds valid BASE/PREFIX declarations to reads and writes', async () => {
  const requests = [];
  const ds = SparklesClient.endpoint(
    'https://example.test/query?tenant=a&default-graph-uri=urn:old',
    {
      updateUrl: 'https://example.test/update?tenant=a',
      fetch: async (input) => {
        const request = new Request(input);
        requests.push({ url: new URL(request.url), body: await request.text() });
        return request.url.includes('/update') ? new Response(null, { status: 204 }) : ask();
      },
    },
  );
  await ds.ask('ASK {}', {
    baseIri: 'urn:base:',
    prefixes: { ex: 'urn:ex:' },
    defaultGraph: ['urn:new'],
    namedGraphs: ['urn:g'],
  });
  assert.equal(requests[0].url.searchParams.get('tenant'), 'a');
  assert.deepEqual(requests[0].url.searchParams.getAll('default-graph-uri'), ['urn:new']);
  assert.equal(requests[0].url.searchParams.get('named-graph-uri'), 'urn:g');
  assert.equal(requests[0].body, 'BASE <urn:base:>\nPREFIX ex: <urn:ex:>\nASK {}');
  await ds.update('INSERT DATA {}', { baseIri: 'urn:base:', prefixes: { ex: 'urn:ex:' } });
  assert.equal(requests[1].url.searchParams.get('tenant'), 'a');
  assert(requests[1].body.startsWith('BASE <urn:base:>\nPREFIX ex: <urn:ex:>'));
});
test('invalid prefix and IRI input is rejected before sending a request', async () => {
  let calls = 0;
  const ds = dataset(async () => {
    calls++;
    return ask();
  });
  for (const options of [
    { prefixes: { 'x:> INSERT DATA {': 'urn:x' } },
    { prefixes: { _: 'urn:x' } },
    { prefixes: { 'x.': 'urn:x' } },
    { prefixes: { x: 'urn:x>\nASK {}' } },
    { baseIri: 'relative' },
    { namedGraphs: ['urn:x%GG'] },
  ])
    await assert.rejects(ds.query('ASK {}', options), InvalidInputError);
  assert.equal(calls, 0);
});
test('Sparkles query parameters carry snapshot, inferred flag, budgets, DESCRIBE settings and the reading of aggregate errors on a branch', async () => {
  let url;
  const ds = dataset(async (input) => {
    url = new URL(input.url);
    return ask();
  });
  await ds.ask('ASK {}', {
    at: 4n,
    timeout: 2000,
    includeInferred: false,
    maxRows: 2,
    maxRowsProduced: 3,
    maxMemoryBytes: 2 << 20,
    describe: { mode: 'scbd', labels: true, reifiers: false, maxTriples: 10, maxDepth: 2 },
    aggregateErrors: 'spec',
  });
  assert.equal(url.pathname, '/wiki/sparql');
  assert.equal(url.searchParams.get('branch'), 'work');
  assert.equal(url.searchParams.get('at'), 'commit:4');
  assert.equal(url.searchParams.get('reasoning'), 'false');
  assert.equal(url.searchParams.get('timeout'), '2');
  for (const [key, value] of Object.entries({
    'max-rows': '2',
    'max-rows-produced': '3',
    'memory-mb': '2',
    describe: 'scbd',
    'describe-labels': 'true',
    'describe-reifiers': 'false',
    'describe-max-triples': '10',
    'describe-max-depth': '2',
    'aggregate-errors': 'spec',
  }))
    assert.equal(url.searchParams.get(key), value);
  await assert.rejects(ds.ask('ASK {}', { maxMemoryBytes: 4 }), UnsupportedError);
  await assert.rejects(ds.ask('ASK {}', { describe: { arbitrary: true } }), UnsupportedError);
  await assert.rejects(ds.ask('ASK {}', { maxRows: 0 }), InvalidInputError);
  await assert.rejects(ds.ask('ASK {}', { aggregateErrors: 'arq' }), InvalidInputError);
});
test('unsupported controls never silently disappear on plain endpoints or graph writes', async () => {
  let calls = 0;
  const fetch = async () => {
    calls++;
    return ask();
  };
  const plain = SparklesClient.endpoint('http://example.test/query', { fetch });
  for (const options of [
    { at: 1 },
    { includeInferred: false },
    { maxRows: 1 },
    { describe: 'cbd' },
    { aggregateErrors: 'jena' },
    { batchBytes: 1024 },
    { bindings: {} },
  ])
    await assert.rejects(plain.query('ASK {}', options), UnsupportedError);
  const ds = dataset(fetch);
  for (const options of [{ noWait: true }, { ifHead: 1n }]) {
    await assert.rejects(ds.update('INSERT DATA {}', options), UnsupportedError);
    await assert.rejects(ds.graphs.delete(factory.defaultGraph(), options), UnsupportedError);
  }
  await assert.rejects(
    ds.graphs.put(factory.blankNode('x'), '', { contentType: 'text/turtle' }),
    InvalidInputError,
  );
  await assert.rejects(ds.graphs.get(undefined, { includeInferred: false }), UnsupportedError);
  assert.equal(calls, 0);
});
test('graph writes forward message, media type, ETag and receipt while branch commits page correctly', async () => {
  const requests = [];
  const client = new SparklesClient('http://example.test', {
    fetch: async (input) => {
      const r = new Request(input);
      requests.push(r);
      return r.url.includes('/commits')
        ? Response.json({ commits: [], next: null })
        : Response.json({
            datasetId: 'id',
            committed: true,
            commit: { seq: 7, kind: 'load', inserted: 2, deleted: 0 },
          });
    },
  });
  const ds = client.dataset('wiki', 'dev /+');
  const receipt = await ds.graphs.put(factory.namedNode('urn:g'), '<urn:s> <urn:p> 1 .', {
    contentType: 'text/turtle',
    ifMatch: 'W/"id-6-ttl"',
    message: 'hello é',
  });
  assert.equal(receipt.commit.seq, 7n);
  assert.equal(requests[0].headers.get('if-match'), 'W/"id-6-ttl"');
  assert.equal(requests[0].headers.get('content-type'), 'text/turtle');
  assert.equal(requests[0].headers.get('sparkles-commit-message'), "UTF-8''hello%20%C3%A9");
  const graphUrl = new URL(requests[0].url);
  assert.equal(graphUrl.pathname, '/wiki/data');
  assert.equal(graphUrl.searchParams.get('branch'), 'dev /+');
  assert.equal(graphUrl.searchParams.get('graph'), 'urn:g');
  assert.equal(graphUrl.searchParams.get('receipt'), 'true');
  await ds.graphs.delete(undefined, { message: 'delete' });
  assert.equal(requests[1].headers.get('sparkles-commit-message'), "UTF-8''delete");
  await ds.commits({ limit: 2, before: 7n });
  const history = new URL(requests[2].url);
  assert.equal(history.pathname, '/api/v1/datasets/wiki/commits');
  assert.equal(history.searchParams.get('branch'), 'dev /+');
  assert.equal(history.searchParams.get('before'), '7');
  assert.equal(history.searchParams.get('limit'), '2');
  await assert.rejects(ds.commits({ before: 1, after: 2 }), InvalidInputError);
});
test('remote unsafe counts and receipt sequence numbers are rejected instead of silently rounded', async () => {
  const ds = dataset(async () => Response.json({ inserted: 9007199254740992, deleted: 0 }));
  await assert.rejects(ds.update('INSERT DATA {}'), InvalidInputError);
  const unsafeReceipt = dataset(async () =>
    Response.json({
      datasetId: 'id',
      committed: true,
      commit: { seq: 9007199254740992, kind: 'update' },
    }),
  );
  await assert.rejects(unsafeReceipt.update('INSERT DATA {}'), InvalidInputError);
});
test('synchronous batches send one update request and refuse asynchronous callbacks', async () => {
  let body,
    calls = 0;
  const ds = dataset(async (input) => {
    calls++;
    body = await input.text();
    return Response.json({ inserted: 2, deleted: 0 });
  });
  await ds.batch((batch) => {
    batch.update('INSERT DATA {}');
    batch.update('DELETE DATA {}');
  });
  assert.equal(body, 'INSERT DATA {}\n;\nDELETE DATA {}');
  assert.equal(calls, 1);
  await assert.rejects(
    ds.batch(async (batch) => {
      batch.update('INSERT DATA {}');
    }),
    UnsupportedError,
  );
  assert.equal(calls, 1);
});
test('safe requests retry bounded status errors and cancel failed response bodies; unsafe requests do not retry', async () => {
  let calls = 0,
    cancels = 0;
  const ds = dataset(
    async () => {
      calls++;
      if (calls < 3)
        return new Response(
          new ReadableStream({
            cancel() {
              cancels++;
            },
          }),
          { status: 503, headers: { 'retry-after': '0' } },
        );
      return ask();
    },
    { maxRetries: 2 },
  );
  assert(await ds.ask('ASK {}'));
  assert.equal(calls, 3);
  assert.equal(cancels, 2);
  let writes = 0;
  const unsafe = dataset(async () => {
    writes++;
    return Response.json({ error: 'busy' }, { status: 503 });
  });
  await assert.rejects(unsafe.update('INSERT DATA {}'));
  assert.equal(writes, 1);
});
test('abort during retry wait stops another request', { timeout: 1500 }, async () => {
  const controller = new AbortController();
  let calls = 0;
  const ds = dataset(async () => {
    calls++;
    setTimeout(() => controller.abort(), 10);
    return new Response(null, { status: 503, headers: { 'retry-after': '1' } });
  });
  await assert.rejects(ds.ask('ASK {}', { signal: controller.signal }), CancelledError);
  assert.equal(calls, 1);
});
test(
  'request abort and local timeout work when an injected fetch never settles',
  { timeout: 1500 },
  async () => {
    const controller = new AbortController();
    const ds = dataset(() => new Promise(() => {}));
    const waiting = ds.ask('ASK {}', { signal: controller.signal });
    controller.abort();
    await assert.rejects(waiting, CancelledError);
    const hold = setTimeout(() => {}, 1000);
    try {
      await assert.rejects(ds.ask('ASK {}', { timeout: 10 }), QueryTimeoutError);
    } finally {
      clearTimeout(hold);
    }
  },
);
test(
  'abort after response headers cancels a blocked query reader and preserves cancellation type',
  { timeout: 1500 },
  async () => {
    const input = stream('{"head":{"vars":["s"]},"results":{"bindings":[', {
      hang: true,
      chunk: 99,
    });
    const controller = new AbortController();
    const ds = dataset(async () => new Response(input.body, { headers: jsonHeaders }));
    const waiting = ds.select('SELECT * WHERE {}', { signal: controller.signal });
    setTimeout(() => controller.abort(), 10);
    await assert.rejects(waiting, CancelledError);
    assert.equal(input.cancels, 1);
    assert.equal(input.body.locked, false);
  },
);
test(
  'close races with pending next and queued next, cancels once and returns no late rows',
  { timeout: 1500 },
  async () => {
    const input = stream(
      '{"head":{"vars":["s"]},"results":{"bindings":[' + JSON.stringify(binding) + ',',
      { hang: true, chunk: 999 },
    );
    const result = await dataset(
      async () => new Response(input.body, { headers: jsonHeaders }),
    ).select('SELECT * WHERE {}');
    assert.equal((await result.next()).value.get('s').value, 'urn:s');
    const pending = result.next(),
      queued = result.next();
    await Promise.all([result.close(), result.close()]);
    assert.equal((await pending).done, true);
    assert.equal((await queued).done, true);
    assert.equal(input.cancels, 1);
    assert.equal(input.body.locked, false);
  },
);
test('priming malformed JSON cancels and releases reader ownership', async () => {
  const input = stream('{"head":{},"results":{"bindings":[null]}}', { hang: true, chunk: 99 });
  await assert.rejects(
    dataset(async () => new Response(input.body, { headers: jsonHeaders })).select(
      'SELECT * WHERE {}',
    ),
    RdfSyntaxError,
  );
  assert.equal(input.cancels, 1);
  assert.equal(input.body.locked, false);
});
test('malformed and mixed SPARQL JSON are rejected including errors after streamed rows', async () => {
  const invalid = [
    '{"boolean":true',
    '{"boolean":true}garbage',
    '{"boolean":1}',
    '{"boolean":true,"results":{"bindings":[]}}',
    '{"results":{"bindings":[]},"boolean":false}',
    '{"results":{"bindings":[],}}',
    '{"results":{"bindings":[{},]}}',
    '{"results":{"bindings":[]},}',
    '{"head":{"vars":["s","s"]},"results":{"bindings":[]}}',
    '{"head":{"vars":["s"]},"results":{"bindings":[{"x":{"type":"uri","value":"urn:x"}}]}}',
    '{"results":{"bindings":[{"s":{"type":"uri","value":"urn:s"} "x":null}]}}',
    '{"boolean":true,"boolean":false}',
    '{"results":{"bindings":[{"s":{"type":"uri","value":"relative"}}]}}',
    '{"head":{},"other":{"a":1,"a":2},"boolean":true}',
  ];
  for (const document of invalid)
    await assert.rejects(consumed(document), RdfSyntaxError, document);
});
test('empty SELECT, late head, extra metadata, and RDF1.2 JSON terms use supplied factories', async () => {
  const marker = new WeakSet();
  const custom = {
    ...factory,
    namedNode(value) {
      const term = factory.namedNode(value);
      marker.add(term);
      return term;
    },
    variable(value) {
      const term = factory.variable(value);
      marker.add(term);
      return term;
    },
  };
  const text = JSON.stringify({
    results: {
      bindings: [
        {
          s: {
            type: 'triple',
            value: {
              subject: { type: 'uri', value: 'urn:s' },
              predicate: { type: 'uri', value: 'urn:p' },
              object: { type: 'literal', value: 'é', 'xml:lang': 'fr', 'its:dir': 'rtl' },
            },
          },
        },
      ],
    },
    head: { vars: ['s'] },
    extension: { nested: [1, null] },
  });
  const result = await dataset(async () => new Response(text, { headers: jsonHeaders })).select(
    'SELECT * WHERE {}',
    { factory: custom },
  );
  const rows = await result.toArray();
  assert.equal(rows[0].get('s').object.direction, 'rtl');
  assert(marker.has(rows[0].get('s').subject));
  assert(marker.has(result.variables[0]));
  assert.deepEqual(
    await (
      await dataset(async () =>
        Response.json({ head: { vars: ['s'] }, results: { bindings: [] } }),
      ).select('SELECT * WHERE {}')
    ).toArray(),
    [],
  );
});
test('SELECT publishes the frozen declared projection before any row in either member order', async () => {
  const vars = ['s', 'never·bound', '0\u0301', '𐐀'];
  const rows = [{}, { 𐐀: binding.s, s: binding.s }, { s: binding.s }];
  for (const bindings of [rows, []]) {
    for (const resultsFirst of [false, true]) {
      const head = { vars };
      const results = { bindings };
      const input = stream(JSON.stringify(resultsFirst ? { results, head } : { head, results }));
      const result = await dataset(
        async () => new Response(input.body, { headers: jsonHeaders }),
      ).select('SELECT * WHERE {}');
      const projection = result.variables;
      const copy = projection.map((v) => v.value);
      assert.deepEqual(copy, vars);
      assert(Object.isFrozen(projection));
      assert.throws(() => projection.reverse(), TypeError);
      assert.throws(() => {
        result.variables = [];
      }, TypeError);
      assert.deepEqual(
        (await result.toArray()).map((row) => vars.map((name) => row.get(name)?.value)),
        bindings.map((row) => vars.map((name) => row[name]?.value)),
      );
      assert.equal(result.variables, projection);
      assert.deepEqual(
        projection.map((v) => v.value),
        copy,
      );
      assert.equal(input.body.locked, false);
    }
  }
});
test('header-first SELECT streams before EOF and rejects a later undeclared key', async () => {
  const prefix = '{"head":{"vars":["未","s"]},"results":{"bindings":[{},';
  for (const tail of ['', JSON.stringify({ extra: binding.s })]) {
    const input = stream(prefix + tail, { chunk: 1, hang: true });
    const ds = dataset(async () => new Response(input.body, { headers: jsonHeaders }));
    const result = await ds.select('SELECT ?未 ?s WHERE {}', { timeout: 1500 });
    const projection = result.variables;
    assert.deepEqual(
      projection.map((v) => v.value),
      ['未', 's'],
    );
    assert.equal((await result.next()).value.size, 0);
    if (tail) await assert.rejects(result.next(), RdfSyntaxError);
    else await result.close();
    assert.equal(result.variables, projection);
    assert.equal(input.cancels, 1);
    assert.equal(input.body.locked, false);
  }
});
test('a late SELECT projection validates every staged row before returning a result', async () => {
  for (const document of [
    { results: { bindings: [binding] } },
    { results: { bindings: [] } },
    { results: { bindings: [binding] }, head: {} },
    { head: {}, results: { bindings: [] } },
    { results: { bindings: [{}, binding] }, head: { vars: ['different'] } },
    { results: { bindings: [] }, head: { vars: ['invalid\n'] } },
  ]) {
    const input = stream(JSON.stringify(document));
    const ds = dataset(async () => new Response(input.body, { headers: jsonHeaders }));
    await assert.rejects(ds.select('SELECT * WHERE {}'), RdfSyntaxError);
    assert.equal(input.body.locked, false);
  }
});
test('late SELECT projection staging is bounded by rows and token units', async () => {
  for (const bindings of [
    Array.from({ length: 10_001 }, () => ({})),
    [{ s: { type: 'literal', value: 'a'.repeat(8 << 20) } }],
  ]) {
    const input = stream(JSON.stringify({ results: { bindings } }), {
      chunk: 1 << 25,
      hang: true,
    });
    const ds = dataset(async () => new Response(input.body, { headers: jsonHeaders }));
    await assert.rejects(ds.select('SELECT * WHERE {}'), BudgetExceededError);
    assert.equal(input.cancels, 1);
    assert.equal(input.body.locked, false);
  }
});
test('late SELECT rejects an over-budget row before waiting for the rest of it', async () => {
  const results = '{"results":{"bindings":[';
  for (const prefix of [
    results + '{},'.repeat(10_000) + '{',
    results + '{"s":{"type":"literal","value":"' + 'a'.repeat((8 << 20) + 1),
    results + '{"s":{"type":' + 'a'.repeat((8 << 20) + 1),
  ]) {
    const input = stream(prefix, { chunk: 1 << 22, hang: true });
    const ds = dataset(async () => new Response(input.body, { headers: jsonHeaders }));
    await assert.rejects(ds.select('SELECT ?s WHERE {}', { timeout: 1500 }), BudgetExceededError);
    assert.equal(input.cancels, 1);
    assert.equal(input.body.locked, false);
  }
});
test('late SELECT admits the exact staging limits and ignores separators and whitespace', async () => {
  const emptyLiteral = '{"s":{"type":"literal","value":""}}';
  const value = 'a'.repeat((8 << 20) - emptyLiteral.length - 2 * 9999);
  const bindings = [{ s: { type: 'literal', value } }, ...Array.from({ length: 9999 }, () => ({}))];
  const document = JSON.stringify({ results: { bindings }, head: { vars: ['s'] } }, null, 1);
  const input = stream(document, { chunk: 1 << 22 });
  const ds = dataset(async () => new Response(input.body, { headers: jsonHeaders }));
  const result = await ds.select('SELECT ?s WHERE {}');
  const rows = await result.toArray();
  assert.equal(rows.length, 10_000);
  assert.equal(rows[0].get('s').value.length, value.length);
  assert.equal(rows[9999].size, 0);
  assert.equal(input.body.locked, false);
});
test('N-Quads handles comments, RDF escapes, direction, Unicode blank labels, nested triple objects and custom factory', async () => {
  const input = stream(
    '# comment\r\n\n_:😀 <urn:p> "line\\n\\t\\b\\f\\r\\\"\\\\\\U0001F600"@en--rtl . # tail\n<urn:s> <urn:p> <<( <urn:a> <urn:b> "é" )>> <urn:g> .',
    { chunk: 1 },
  );
  let named = 0;
  const custom = {
    ...factory,
    namedNode(value) {
      named++;
      return factory.namedNode(value);
    },
  };
  const result = await dataset(
    async () => new Response(input.body, { headers: { 'content-type': 'application/n-quads' } }),
  ).construct('CONSTRUCT {} WHERE {}', { factory: custom });
  const rows = await result.toArray();
  assert.equal(rows.length, 2);
  assert.equal(rows[0].object.direction, 'rtl');
  assert.equal(rows[0].object.value, 'line\n\t\b\f\r"\\😀');
  assert.equal(rows[1].object.termType, 'Quad');
  assert.equal(rows[1].graph.value, 'urn:g');
  assert(named >= 5);
  assert.equal(input.body.locked, false);
});
test('N-Quads rejects malformed syntax and invalid UTF-8 with typed errors', async () => {
  for (const text of [
    '<urn:s><urn:p> "x" .',
    '<urn:s> <urn:p> "unfinished .',
    '<urn:s> <urn:p> "bad\\q" .',
    '<urn:s> <urn:p> "bad\\uD800" .',
    '<relative> <urn:p> "x" .',
    '"s" <urn:p> "x" .',
    '<urn:s> _:p "x" .',
    '<urn:s> <urn:p> "x" "graph" .',
    '<urn:s> <urn:p> "x"@en--bad .',
    '<urn:s> <urn:p> <urn:o> . extra',
  ]) {
    const ds = dataset(
      async () => new Response(text, { headers: { 'content-type': 'application/n-quads' } }),
    );
    await assert.rejects(
      (await ds.construct('CONSTRUCT {} WHERE {}')).toArray(),
      RdfSyntaxError,
      text,
    );
  }
  const input = stream(new Uint8Array([0xc3, 0x28]));
  await assert.rejects(
    (
      await dataset(
        async () =>
          new Response(input.body, { headers: { 'content-type': 'application/n-quads' } }),
      ).construct('CONSTRUCT {} WHERE {}')
    ).toArray(),
    RdfSyntaxError,
  );
});
test('CSRF follows session changes and typed admin shares basic authorization and credentials', async () => {
  const requests = [];
  let sessions = 0;
  const client = new SparklesClient('http://example.test', {
    credentials: 'include',
    basic: { username: 'ü', password: 'secret' },
    fetch: async (input) => {
      const r = new Request(input);
      requests.push(r);
      if (r.url.endsWith('/api/v1/auth/me'))
        return Response.json({ csrfToken: 'session' + ++sessions });
      return Response.json({ inserted: 0, deleted: 0 });
    },
  });
  await client.dataset('wiki').update('INSERT DATA {}');
  await client.api.DELETE('/api/v1/datasets/{ds}', { params: { path: { ds: 'wiki' } } });
  const writes = requests.filter((r) => r.method !== 'GET');
  assert.equal(writes[0].headers.get('x-sparkles-csrf'), 'session1');
  assert.equal(writes[1].headers.get('x-sparkles-csrf'), 'session2');
  assert(
    requests.every(
      (r) =>
        r.credentials === 'include' &&
        r.headers.get('authorization') === 'Basic ' + Buffer.from('ü:secret').toString('base64'),
    ),
  );
});
test('structured write errors retain validation and request id; ETag failures are conflicts', async () => {
  const ds = dataset(async () =>
    Response.json(
      { error: 'rejected', validation: { conforms: false, count: 1 } },
      { status: 422, headers: { 'x-request-id': 'request' } },
    ),
  );
  await assert.rejects(
    ds.update('INSERT DATA {}'),
    (e) =>
      e instanceof WriteRejectedError &&
      e.details.validation.count === 1 &&
      e.details.requestId === 'request',
  );
  const conflict = dataset(async () => Response.json({ error: 'etag mismatch' }, { status: 412 }));
  await assert.rejects(
    conflict.graphs.put(undefined, '', { contentType: 'text/turtle', ifMatch: 'old' }),
    ConflictError,
  );
});

test('history counts convert safely to bigint and branch identity survives next-page URLs', async () => {
  const ds = dataset(async () =>
    Response.json({
      dataset: 'wiki',
      datasetId: 'id',
      head: 5,
      firstRetained: 0,
      oldestReconstructable: null,
      complete: true,
      commits: [
        {
          seq: 5,
          parent: 4,
          inserted: 1,
          deleted: 0,
          quads: 7,
          parents: [{ branchId: 'b', seq: 4 }],
          mergedFrom: { branchId: 'a', seq: 3 },
        },
      ],
      next: '/api/v1/datasets/wiki/commits?before=5&limit=1',
    }),
  );
  const page = await ds.commits({ limit: 1 });
  assert.equal(page.head, 5n);
  assert.equal(page.commits[0].seq, 5n);
  assert.equal(page.commits[0].parents[0].seq, 4n);
  assert.equal(new URL(page.next, 'http://example.test').searchParams.get('branch'), 'work');
  const unsafe = dataset(async () => Response.json({ head: 9007199254740992, commits: [] }));
  await assert.rejects(unsafe.commits(), InvalidInputError);
});
test(
  'graph response bodies and typed admin bodies remain cancellable with injected transports',
  { timeout: 1500 },
  async () => {
    const input = stream('', { hang: true });
    const controller = new AbortController();
    const ds = dataset(async () => new Response(input.body));
    const response = await ds.graphs.get(undefined, { signal: controller.signal });
    const waiting = response.text();
    controller.abort();
    await assert.rejects(waiting, CancelledError);
    assert.equal(input.cancels, 1);
    assert.equal(input.body.locked, false);
  },
);
test(
  'late responses from aborted injected fetches are cancelled when they eventually arrive',
  { timeout: 1500 },
  async () => {
    let deliver;
    const controller = new AbortController();
    const input = stream('', { hang: true });
    const ds = dataset(
      () =>
        new Promise((resolve) => {
          deliver = resolve;
        }),
    );
    const waiting = ds.ask('ASK {}', { signal: controller.signal });
    await new Promise((resolve) => setImmediate(resolve));
    controller.abort();
    await assert.rejects(waiting, CancelledError);
    deliver(new Response(input.body));
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(input.cancels, 1);
  },
);

test(
  'cancellation and timeout interrupt a CSRF provider that never settles before dispatch',
  { timeout: 1500 },
  async () => {
    let sent = 0;
    const client = new SparklesClient('http://example.test', {
      credentials: 'include',
      csrfToken: () => new Promise(() => {}),
      fetch: async () => {
        sent++;
        return ask();
      },
    });
    const controller = new AbortController();
    const waiting = client.dataset('wiki').update('INSERT DATA {}', { signal: controller.signal });
    setTimeout(() => controller.abort(), 10);
    await assert.rejects(waiting, CancelledError);
    const hold = setTimeout(() => {}, 1000);
    try {
      await assert.rejects(
        client.dataset('wiki').update('INSERT DATA {}', { timeout: 10 }),
        QueryTimeoutError,
      );
    } finally {
      clearTimeout(hold);
    }
    assert.equal(sent, 0);
  },
);

test('noCache reaches Sparkles while unsupported union settings and plain endpoint cache extensions fail before dispatch', async () => {
  let url;
  const ds = dataset(async (input) => {
    url = new URL(input.url);
    return ask();
  });
  await ds.ask('ASK {}', { noCache: true });
  assert.equal(url.searchParams.get('nocache'), 'true');
  await assert.rejects(ds.ask('ASK {}', { unionDefaultGraph: false }), UnsupportedError);
  const plain = SparklesClient.endpoint('http://example.test/query', { fetch: async () => ask() });
  await assert.rejects(plain.ask('ASK {}', { noCache: true }), UnsupportedError);
});
test(
  'aborting while an error body is being read preserves typed cancellation',
  { timeout: 1500 },
  async () => {
    const input = stream('{', { hang: true });
    const controller = new AbortController();
    const waiting = dataset(async () => new Response(input.body, { status: 400 })).update(
      'INSERT DATA {}',
      { signal: controller.signal },
    );
    setTimeout(() => controller.abort(), 10);
    await assert.rejects(waiting, CancelledError);
    assert.equal(input.cancels, 1);
  },
);
test('valid RDFJS factories without an optional variable constructor still produce SELECT metadata', async () => {
  const custom = { ...factory, variable: undefined };
  const result = await dataset(async () =>
    Response.json({ head: { vars: ['s'] }, results: { bindings: [binding] } }),
  ).select('SELECT * WHERE {}', { factory: custom });
  assert.equal(result.variables[0].value, 's');
  assert.equal((await result.toArray())[0].get('s').value, 'urn:s');
});

test('Graph Store accepts streamed RDF request bodies in Node Fetch', async () => {
  let text;
  const ds = dataset(async (request) => {
    text = await request.text();
    return Response.json({
      datasetId: 'id',
      committed: true,
      commit: { seq: 1, kind: 'gsp-post' },
    });
  });
  const body = new ReadableStream({
    start(c) {
      c.enqueue(new TextEncoder().encode('<urn:s> <urn:p> "streamed" .'));
      c.close();
    },
  });
  const receipt = await ds.graphs.post(undefined, body, { contentType: 'application/n-triples' });
  assert.equal(receipt.commit.seq, 1n);
  assert.equal(text, '<urn:s> <urn:p> "streamed" .');
});

test('queries and Explain share sparse inference overrides on historical reads', async () => {
  const requests = [];
  const ds = dataset(async (request) => {
    const url = new URL(request.url);
    requests.push(url.searchParams);
    return url.pathname.endsWith('/sparql/plan')
      ? Response.json({ algebra: 'ask', plan: {} })
      : ask();
  });
  for (const run of [ds.ask.bind(ds), ds.explain.bind(ds)]) {
    await run('ASK {}', { at: 5, inference: { profile: 'owl-ql', maxDerived: 17 } });
    const inherited = requests.at(-1);
    assert.equal(inherited.get('at'), 'commit:5');
    assert.equal(inherited.has('reasoning'), false);
    assert.equal(inherited.get('reasoningProfile'), 'owl-ql');
    assert.equal(inherited.get('maxDerived'), '17');
    await run('ASK {}', { inference: { mode: 'off' } });
    assert.equal(requests.at(-1).get('reasoning'), 'false');
    await run('ASK {}', { inference: { mode: 'demand', profile: 'auto' } });
    assert.equal(requests.at(-1).get('reasoning'), 'demand');
    assert.equal(requests.at(-1).get('reasoningProfile'), 'auto');
    const count = requests.length;
    for (const inference of [
      { mode: 'classify' },
      { maxDerived: 0 },
      { maxDerived: NaN },
      { maxDerived: Infinity },
      { maxDerived: 1.5 },
      { maxDerived: null },
      { mode: 'off', profile: 'owl-ql' },
      { mode: 'materialized', maxDerived: 1 },
      { profile: 'unknown' },
      { maxDerive: 1 },
    ])
      await assert.rejects(run('ASK {}', { inference }), InvalidInputError);
    await assert.rejects(
      run('ASK {}', { includeInferred: false, inference: { mode: 'auto' } }),
      InvalidInputError,
    );
    assert.equal(requests.length, count);
  }
});

test('timeouts cannot overflow timers, renew during retries or silently disable limits', async () => {
  let requests = 0;
  const ds = dataset(async () => {
    requests++;
    return new Response(null, { status: 503, headers: { 'retry-after': '2' } });
  });
  for (const timeout of [-1, NaN, Infinity, 0.5, 2 ** 31, Number.MAX_SAFE_INTEGER])
    await assert.rejects(ds.ask('ASK {}', { timeout }), InvalidInputError);
  await assert.rejects(ds.ask('ASK {}', { timeout: 0 }), QueryTimeoutError);
  assert.equal(requests, 0);
  await assert.rejects(ds.ask('ASK {}', { timeout: 25 }), QueryTimeoutError);
  assert.equal(requests, 1);
});

test('the transfer idle clock bounds a stalled body independently of the operation', async () => {
  const ds = dataset(
    async () =>
      new Response(new ReadableStream({}), {
        headers: { ...jsonHeaders, 'x-request-id': 'stalled' },
      }),
    { transferIdleTimeout: 20 },
  );
  await assert.rejects(
    ds.ask('ASK {}', { timeout: 2000 }),
    (e) =>
      e instanceof QueryTimeoutError &&
      e.details.phase === 'transfer' &&
      e.details.requestId === 'stalled',
  );
});

test('503 diagnostics distinguish cancellation, timeout, explicit busy and budget refusals', async () => {
  for (const [code, Class] of [
    ['cancelled', CancelledError],
    ['timeout', QueryTimeoutError],
    ['writer-busy', BusyError],
  ]) {
    let attempts = 0;
    const ds = dataset(async () => {
      attempts++;
      return Response.json(
        { code, retryable: false, requestId: 'body-id' },
        {
          status: 503,
          headers: { 'retry-after': '0', 'x-request-id': 'header-id' },
        },
      );
    });
    await assert.rejects(
      ds.ask('ASK {}'),
      (e) =>
        e instanceof Class &&
        e.details.code === code &&
        e.details.requestId === 'body-id' &&
        !e.details.retryable,
    );
    assert.equal(attempts, 1);
  }
  const ds = dataset(
    async () =>
      new Response(
        '{"error":"limit","budget":"server-memory","limit":9007199254740993,"requested":18446744073709551615}',
        {
          status: 503,
          headers: { 'content-type': 'application/json', 'x-request-id': 'header-id' },
        },
      ),
    { maxRetries: 0 },
  );
  await assert.rejects(
    ds.ask('ASK {}'),
    (e) =>
      e instanceof BudgetExceededError &&
      e.details.requestId === 'header-id' &&
      e.details.limit === '9007199254740993' &&
      e.details.requested === '18446744073709551615',
  );
});

test(
  'a diagnostic larger than 64 KiB is cancelled without trusting its JSON prefix',
  { timeout: 1500 },
  async () => {
    const source = stream('{"requestId":"wrong"}' + ' '.repeat(65537), { chunk: 8192, hang: true });
    const ds = dataset(
      async () =>
        new Response(source.body, {
          status: 400,
          headers: { 'x-request-id': 'header-id' },
        }),
    );
    await assert.rejects(
      ds.ask('ASK {}'),
      (e) =>
        e instanceof InvalidInputError &&
        e.details.truncated &&
        e.details.requestId === 'header-id',
    );
    assert.equal(source.cancels, 1);
  },
);

test('empty write successes and unverifiable receipts stay distinct and never replay', async () => {
  let requests = 0;
  const ds = dataset(
    async () =>
      new Response(requests++ ? '{' : '  ', {
        headers: { 'content-type': 'application/json', 'x-request-id': 'write-id' },
      }),
  );
  assert.equal((await ds.update('INSERT DATA {}')).countsReported, false);
  await assert.rejects(
    ds.update('INSERT DATA {}'),
    (e) =>
      e instanceof SparklesError &&
      e.cause instanceof SyntaxError &&
      e.details.requestId === 'write-id' &&
      e.details.writeOutcome === 'unknown' &&
      !e.details.retryable,
  );
  assert.equal(requests, 2);
});

test('a transfer failure after graph headers preserves its cause and request id', async () => {
  const failure = new Error('producer failed');
  const ds = dataset(
    async () =>
      new Response(
        new ReadableStream({
          pull(controller) {
            controller.error(failure);
          },
        }),
        { headers: { 'content-type': 'application/n-triples', 'x-request-id': 'graph-id' } },
      ),
  );
  const graph = await ds.construct('CONSTRUCT WHERE {?s ?p ?o}');
  await assert.rejects(
    graph.toArray(),
    (e) => e instanceof SparklesError && e.cause === failure && e.details.requestId === 'graph-id',
  );
});

test('typed administrative failures stop at the same byte limit', { timeout: 2000 }, async () => {
  const source = stream('x'.repeat(65537), { chunk: 8192, hang: true });
  const client = new SparklesClient('http://example.test', {
    fetch: async () =>
      new Response(source.body, {
        status: 500,
        headers: { 'x-request-id': 'admin-id' },
      }),
  });
  const { response, error } = await client.api.GET('/api/v1/datasets');
  assert.equal(response.headers.get('x-request-id'), 'admin-id');
  assert.deepEqual(error, { truncated: true });
  assert.equal(source.cancels, 1);
});

test('Explain identifies malformed success payloads', async () => {
  const ds = dataset(async () => new Response('{', { headers: { 'x-request-id': 'explain-id' } }));
  await assert.rejects(
    ds.explain('ASK {}'),
    (e) =>
      e instanceof InvalidInputError &&
      e.cause instanceof SyntaxError &&
      e.details.requestId === 'explain-id',
  );
});

test('a lost write response preserves its cause and forbids replay', async () => {
  const cause = new TypeError('disconnected');
  let calls = 0;
  const ds = dataset(async () => {
    calls++;
    throw cause;
  });
  await assert.rejects(
    ds.update('INSERT DATA {}'),
    (e) =>
      e instanceof SparklesError &&
      e.cause === cause &&
      e.details.writeOutcome === 'unknown' &&
      !e.details.retryable,
  );
  assert.equal(calls, 1);
  const invalid = dataset(async () => Response.json({ inserted: true, deleted: 0 }));
  await assert.rejects(
    invalid.update('INSERT DATA {}'),
    (e) => e.details.writeOutcome === 'unknown',
  );
});

test('malformed receipt integers never turn into commit identifiers or counts', async () => {
  for (const commit of [
    { seq: null },
    { seq: true },
    { seq: false },
    { seq: 5, inserted: false },
  ]) {
    const ds = dataset(async () => Response.json({ datasetId: 'id', committed: true, commit }));
    await assert.rejects(
      ds.update('INSERT DATA {}'),
      (e) =>
        e instanceof InvalidInputError &&
        e.details.writeOutcome === 'unknown' &&
        !e.details.retryable,
    );
  }
});

test('invalid UTF-8 in a diagnostic preserves the cause and the readable text', async () => {
  const ds = dataset(
    async () =>
      new Response(
        new Blob(['{"code":"cancelled","error":"bad ', new Uint8Array([0xff]), ' input"}']),
        { status: 503, headers: { 'content-type': 'application/json', 'retry-after': '0' } },
      ),
  );
  await assert.rejects(
    ds.ask('ASK {}'),
    (e) => e instanceof CancelledError && e.message === 'bad � input' && !e.details.retryable,
  );
  const plain = dataset(async () => new Response(new Uint8Array([65, 255, 66]), { status: 400 }));
  await assert.rejects(plain.ask('ASK {}'), (e) => e.message === 'A�B');
});

test('a JSON reviver without source context cannot erase a budget field', async () => {
  const ds = dataset(async () =>
    Response.json({ budget: 'rows', limit: 2 ** 53, requested: 2 ** 54 }, { status: 507 }),
  );
  const parse = JSON.parse;
  try {
    JSON.parse = (text, reviver) => parse(text, reviver && ((key, value) => reviver(key, value)));
    await assert.rejects(
      ds.ask('ASK {}'),
      (e) =>
        e instanceof BudgetExceededError &&
        e.details.limit === 2 ** 53 &&
        e.details.requested === 2 ** 54,
    );
  } finally {
    JSON.parse = parse;
  }
});

test('a remote query refuses a DESCRIBE callback', async () => {
  const fetch = async () => assert.fail('nothing is sent');
  const ds = new SparklesClient('http://example.test', { fetch }).dataset('kb');
  for (const describe of [() => '', { handler: () => '' }])
    await assert.rejects(
      async () => ds.describe('DESCRIBE <urn:a>', { describe }),
      UnsupportedError,
    );
});

test('Fetch defaults are private, copied at construction and replaced per query', async () => {
  const requests = [];
  const fetch = async (request) => {
    requests.push({ p: new URL(request.url).searchParams, body: await request.text() });
    return ask();
  };
  const defaults = {
    prefixes: { ex: 'urn:a:' },
    describe: { mode: 'scbd', labels: true },
    noCache: true,
  };
  const make = () =>
    new SparklesClient('http://example.test', { fetch, queryDefaults: defaults }).dataset('kb');
  const a = make();
  defaults.prefixes.ex = 'urn:b:';
  defaults.describe.labels = false;
  const b = make();
  await a.ask('ASK {}');
  await b.ask('ASK {}');
  await a.ask('ASK {}', { describe: 'outgoing', noCache: false });
  await a.ask('ASK {}');
  assert.match(requests[0].body, /urn:a:/);
  assert.match(requests[1].body, /urn:b:/);
  assert.deepEqual(
    requests.map(({ p }) => p.get('describe-labels')),
    ['true', 'false', null, 'true'],
  );
  assert.equal(requests[2].p.get('describe'), 'outgoing');
  assert.equal(requests[2].p.get('nocache'), 'false');
});

test('unsupported Fetch options and invalid DESCRIBE values fail before dispatch', async () => {
  let calls = 0;
  const fetch = async () => {
    calls++;
    return ask();
  };
  const ds = dataset(fetch);
  for (const describe of [
    null,
    [],
    'typo',
    { mode: 0 },
    { labels: 1 },
    { maxTriples: 0 },
    { maxDepth: 2 ** 32 },
  ])
    await assert.rejects(ds.query('DESCRIBE <urn:a>', { describe }), InvalidInputError);
  for (const options of [
    { allowMaterialization: false },
    { allowMaterialization: true },
    { onProgress() {} },
    { noWait: false },
    { unknown: true },
  ])
    await assert.rejects(ds.query('ASK {}', options), UnsupportedError);
  for (const run of [
    () =>
      SparklesClient.endpoint('https://example.test', { fetch }).ask('ASK {}', {
        execution: 'auto',
      }),
    () =>
      ds.batch(() => assert.fail('unsupported batch must not call the producer'), { ifHead: 1 }),
    () => ds.explain('ASK {}', { factory }),
    () => ds.explain('ASK {}', { allowMaterialization: true }),
    () => ds.graphs.get(undefined, { execution: 'streaming' }),
    () => ds.graphs.post(undefined, '', { ifMatch: 'etag' }),
    () => ds.update('INSERT DATA {}', { onProgress() {} }),
    () => ds.commits({ at: 1 }),
    () => ds.previewUpdate('INSERT DATA {}', { onProgress() {} }),
  ])
    await assert.rejects(run(), UnsupportedError);
  assert.equal(calls, 0);
});

test('portable query settings validate scope, method, body and unsupported controls', async () => {
  const calls = [];
  const client = new SparklesClient('https://example.test', {
    fetch: async (request) => {
      calls.push([request.method, new URL(request.url).pathname, await request.text()]);
      return Response.json(
        request.url.endsWith('/settings/describe')
          ? {
              mode: 'scbd',
              labels: true,
              reifiers: false,
              maxDepth: null,
              maxTriples: 7,
              source: 'dataset',
              modes: ['cbd', 'scbd', 'outgoing'],
            }
          : { mode: 'spec', source: 'dataset', modes: ['jena', 'spec', 'sparkles'] },
      );
    },
  });
  const { settings } = client.dataset('wiki books');
  assert.deepEqual(await settings.describe.get(), {
    mode: 'scbd',
    labels: true,
    reifiers: false,
    maxTriples: 7,
  });
  await settings.describe.set({ mode: 'outgoing', labels: false });
  assert.equal((await settings.aggregateErrors.set({ mode: 'spec' })).mode, 'spec');
  await settings.describe.reset();
  await assert.rejects(settings.describe.set({ maxDepth: -1 }), InvalidInputError);
  await assert.rejects(settings.describe.set({ typo: true }), UnsupportedError);
  await assert.rejects(settings.describe.get({ noWait: true }), UnsupportedError);
  await assert.rejects(client.dataset('wiki', 'draft').settings.describe.reset(), UnsupportedError);
  await assert.rejects(
    SparklesClient.endpoint('http://example.test').settings.describe.get(),
    UnsupportedError,
  );
  assert.deepEqual(calls, [
    ['GET', '/api/v1/datasets/wiki%20books/settings/describe', ''],
    [
      'PUT',
      '/api/v1/datasets/wiki%20books/settings/describe',
      '{"mode":"outgoing","labels":false}',
    ],
    ['PUT', '/api/v1/datasets/wiki%20books/settings/aggregate-errors', '{"mode":"spec"}'],
    ['DELETE', '/api/v1/datasets/wiki%20books/settings/describe', ''],
  ]);
});

test('split JSON strings retain escape and UTF-8 state across refills', async () => {
  for (const chunk of [1, 7, 8192]) {
    const value = 'a"\\🪐\n'.repeat(chunk === 1 ? 50 : 8192);
    const input = stream(
      JSON.stringify({
        head: { vars: ['s'] },
        results: { bindings: [{ s: { type: 'literal', value } }] },
      }),
      { chunk },
    );
    const ds = dataset(async () => new Response(input.body, { headers: jsonHeaders }));
    const result = await ds.select('SELECT * WHERE {}');
    assert.equal((await result.toArray())[0].get('s').value, value);
  }
});

test('split SELECT and graph responses agree on triple terms', async () => {
  const cases = JSON.parse(
    readFileSync(new URL('../../../testsuite/consolidation/results.json', import.meta.url), 'utf8'),
  );
  const read = (text, type) =>
    dataset(async () => new Response(stream(text).body, { headers: { 'content-type': type } }));
  const select = (text) => read(text, jsonHeaders['content-type']).select('SELECT * WHERE {}');
  const graph = (text) => read(text, 'application/n-quads').construct('CONSTRUCT {} WHERE {}');
  const rows = await (await select(JSON.stringify(cases.solutions))).toArray();
  const quads = await (await graph(cases.quads)).toArray();
  assert.equal(rows.length, 2);
  assert.equal(quads.length, 2);
  assert.equal(rows[0].get('s').value, 'café');
  assert(rows[1].get('s').equals(quads[1].object));
  await assert.rejects(async () => (await select(cases.badSolutions)).toArray());
  await assert.rejects(async () => (await graph(cases.badQuads)).toArray());
});
