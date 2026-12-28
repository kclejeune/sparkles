import test from 'node:test';
import { createServer } from 'node:http';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  BudgetExceededError,
  CancelledError,
  InvalidInputError,
  NotFoundError,
  PermissionDeniedError,
  RdfSyntaxError,
  SparklesClient,
  SparqlSyntaxError,
  UnsupportedError,
  WriteRejectedError,
} from '../dist/index.js';

const api = JSON.parse(readFileSync(new URL('../../../docs/openapi.json', import.meta.url)));
const previewMediaType = 'application/vnd.sparkles.update-preview+json';
const insert = 'INSERT DATA { <urn:s> <urn:p> "é" }';
const remove = 'DELETE DATA { <urn:s> <urn:p> "é" }';
const unsupportedLoad = 'LOAD <urn:unsupported-scheme>';
const noContent = () => new Response(null, { status: 204 });
const endpoint = (fetch) =>
  new SparklesClient('https://example.test/service', { fetch, maxRetries: 1 }).dataset(
    'wiki',
    'dev',
  );

const advertised = () =>
  Response.json({
    paths: { '/{ds}/update': { post: { requestBody: { content: { [previewMediaType]: {} } } } } },
  });
const dataset = (fetch) =>
  endpoint((request) => (request.method === 'GET' ? advertised() : fetch(request)));

test('only an advertised preview representation on the update POST admits a preview', async () => {
  for (const response of [
    new Response(null, { status: 404 }),
    new Response(null, { status: 405 }),
    new Response('not JSON'),
    Response.json({ paths: {} }),
    Response.json({
      paths: {
        '/{ds}/update': {
          post: {
            requestBody: {
              content: {
                'application/sparql-update': {},
                [previewMediaType]: [],
              },
            },
          },
        },
      },
    }),
    Response.json({
      paths: {
        '/{ds}/sparql': {
          post: {
            requestBody: {
              content: {
                [previewMediaType]: {},
              },
            },
          },
        },
      },
    }),
  ]) {
    const requests = [];
    const ds = endpoint((request) => {
      requests.push([request.method, request.url, request.redirect, request.body]);
      return response;
    });
    await assert.rejects(ds.previewUpdate(insert), UnsupportedError);
    assert.deepEqual(requests, [
      ['GET', 'https://example.test/service/api/v1/openapi.json', 'error', null],
    ]);
  }
});

function preview(outcome, options = {}) {
  const candidate = outcome !== 'no-change';
  const status = outcome === 'rejected' ? 422 : 200;
  return Response.json(
    {
      dryRun: true,
      committed: false,
      wouldCommit: candidate,
      dataset: 'wiki',
      datasetId: 'id',
      commit: {
        seq: candidate ? 8 : 7,
        parent: candidate ? 7 : 6,
        kind: 'update',
        generation: 'gen-0000',
        ref: candidate ? 'commit:8' : 'commit:7',
        bulk: false,
        inserted: 1,
        deleted: 0,
      },
      head: 7,
      outcome,
      graphs: candidate ? [{ graph: null, inserted: 1, deleted: 0 }] : [],
      storage: { status: 'fits' },
      ...options,
    },
    { status, headers: { 'Sparkles-Dry-Run': 'true', 'Sparkles-Dry-Run-Outcome': outcome } },
  );
}

test('plain endpoints refuse previews before dispatch', async () => {
  const plain = SparklesClient.endpoint('https://example.test/query', {
    updateUrl: 'https://example.test/update',
    fetch: () => assert.fail('A generic endpoint must receive no preview request'),
  });
  await assert.rejects(plain.previewUpdate(insert), UnsupportedError);
});

test('preview uses a single preview-only envelope for the named branch and preserves options', async () => {
  const text = 'INSERT DATA { <urn:s> <urn:p> "é &update=x&query=y \\n \\"" }';
  const bodies = [];
  const ds = dataset(async (request) => {
    const url = new URL(request.url);
    assert.equal(request.method, 'POST');
    assert.equal(request.redirect, 'error');
    assert.equal(url.pathname, '/service/wiki/update');
    assert.deepEqual([...url.searchParams.keys()].sort(), ['branch', 'changes', 'timeout']);
    assert.equal(url.searchParams.get('branch'), 'dev');
    assert.equal(url.searchParams.get('changes'), '2');
    assert.equal(url.searchParams.get('timeout'), '10');
    assert.equal(request.headers.get('content-type'), previewMediaType);
    assert.equal(request.headers.get('Sparkles-Dry-Run'), null);
    assert.equal(request.headers.get('Sparkles-Commit-Message'), "UTF-8''review");
    assert.equal(request.headers.get('accept'), 'application/json');
    const raw = await request.text();
    assert.equal(raw.includes('&'), false);
    assert.equal(new URLSearchParams(raw).has('update'), false);
    assert.equal(new URLSearchParams(raw).has('query'), false);
    const decoded = JSON.parse(raw);
    assert.deepEqual(Object.keys(decoded), ['previewUpdate']);
    bodies.push(decoded.previewUpdate);
    return preview('commit', {
      changes: {
        total: 1,
        limit: 2,
        truncated: false,
        quads: [{ op: '+', graph: null, subject: '<urn:s>', predicate: '<urn:p>', object: '"é"' }],
      },
    });
  });
  const result = await ds.previewUpdate(text, {
    changes: 2,
    timeout: 10_000,
    message: 'review',
    baseIri: 'urn:base:',
    prefixes: { ex: 'urn:ex:' },
  });
  assert.deepEqual(bodies, ['BASE <urn:base:>\nPREFIX ex: <urn:ex:>\n' + text]);
  assert.equal(result.outcome, 'commit');
  assert.equal(result.committed, false);
  assert.equal(result.head, 7n);
  assert.equal(result.commit.seq, 8n);
  assert.deepEqual(result.graphs, [{ graph: null, inserted: 1n, deleted: 0n }]);
  assert.equal(result.changes.total, 1n);
});

test('a legacy backend has no update selector when discovery reaches a capable backend', async () => {
  const text = 'INSERT DATA { <urn:legacy> <urn:p> "&update=other&query=old" }';
  for (const rewrite of [undefined, '', 'application/x-www-form-urlencoded']) {
    const requests = [];
    const legacyData = new Set();
    let legacyHead = 7;
    const ds = endpoint(async (request) => {
      const url = new URL(request.url);
      const raw = await request.text();
      requests.push([request.method, raw]);
      if (request.method === 'GET') return Response.json(api);
      const contentType = rewrite ?? request.headers.get('content-type');
      const fields = new URLSearchParams(url.search);
      if (contentType === 'application/x-www-form-urlencoded')
        for (const [key, value] of new URLSearchParams(raw)) fields.append(key, value);
      const legacyText = contentType === 'application/sparql-update' ? raw : fields.get('update');
      if (!legacyText?.trim())
        return Response.json({ error: "missing 'update' parameter" }, { status: 400 });
      legacyData.add(legacyText);
      legacyHead++;
      return noContent();
    });
    const outcome = await ds.previewUpdate(text).catch((error) => error);
    assert.deepEqual([...legacyData], []);
    assert.equal(legacyHead, 7);
    assert.deepEqual(
      requests.map(([method]) => method),
      ['GET', 'POST'],
    );
    assert.deepEqual(JSON.parse(requests[1][1]), { previewUpdate: text });
    assert(outcome instanceof UnsupportedError);
    assert.equal(outcome.details.status, 400);
  }
});

test('the preview requires marked responses and preserves ordinary HTTP failures', async () => {
  for (const [response, expected] of [
    [noContent, RdfSyntaxError],
    [() => preview('commit', { committed: true }), RdfSyntaxError],
    [() => preview('commit', { outcome: 'no-change' }), RdfSyntaxError],
    [() => preview('commit', { head: Number.MAX_SAFE_INTEGER + 1 }), InvalidInputError],
    [() => Response.json({ error: 'bad syntax', line: 1 }, { status: 400 }), SparqlSyntaxError],
    [() => Response.json({ error: 'bad value' }, { status: 400 }), InvalidInputError],
    [() => Response.json({ error: 'forbidden' }, { status: 403 }), PermissionDeniedError],
    [() => Response.json({ error: 'unknown dataset' }, { status: 404 }), NotFoundError],
    [() => Response.json({ error: 'too large' }, { status: 413 }), /too large/],
    [
      () => Response.json({ error: 'unsupported representation' }, { status: 415 }),
      UnsupportedError,
    ],
    [() => Response.json({ code: 'guard', error: 'refused' }, { status: 422 }), WriteRejectedError],
    [() => Response.json({ code: 'unavailable' }, { status: 503 }), /503/],
  ]) {
    let calls = 0;
    const ds = dataset(async (request) => {
      assert.equal(request.method, 'POST');
      calls++;
      return response();
    });
    await assert.rejects(ds.previewUpdate(insert), expected);
    assert.equal(calls, 1);
  }
});

test('a marked HTTP refusal returns its typed candidate', async () => {
  const ds = dataset(async (request) => {
    assert.equal(request.method, 'POST');
    return preview('rejected', { error: 'guard refused' });
  });
  const result = await ds.previewUpdate(insert);
  assert.equal(result.outcome, 'rejected');
  assert.equal(result.committed, false);
  assert.equal(result.wouldCommit, true);
  assert.equal(result.commit.seq, 8n);
  assert.equal(result.error, 'guard refused');
});

test('preview does not follow 307 or 308, retry, or fall back to a raw update', async () => {
  for (const status of [307, 308]) {
    const calls = [];
    const ds = dataset(async (request) => {
      calls.push(new URL(request.url).pathname);
      assert.equal(request.redirect, 'error');
      assert.equal(request.headers.get('content-type'), previewMediaType);
      return new Response(null, { status, headers: { location: '/legacy/update' } });
    });
    await assert.rejects(ds.previewUpdate(insert), (error) => error.details?.status === status);
    assert.deepEqual(calls, ['/service/wiki/update']);
  }
});

test('advertisement is rechecked before each preview, even on the same dataset', async () => {
  const methods = [];
  const ds = endpoint(async (request) => {
    methods.push(request.method);
    if (request.method === 'POST') return preview('commit');
    return methods.length === 1 ? advertised() : Response.json({ paths: {} });
  });
  await ds.previewUpdate(insert);
  await assert.rejects(ds.previewUpdate(insert), UnsupportedError);
  assert.deepEqual(methods, ['GET', 'POST', 'GET']);
});

test('aborting a preview cancels its POST even with a stalled injected fetch', async () => {
  const controller = new AbortController();
  let dispatched;
  const started = new Promise((resolve) => {
    dispatched = resolve;
  });
  let calls = 0;
  const ds = dataset(async () => {
    calls++;
    dispatched();
    return new Promise(() => {});
  });
  const pending = ds.previewUpdate(insert, { signal: controller.signal });
  await started;
  controller.abort();
  await assert.rejects(pending, CancelledError);
  assert.equal(calls, 1);
});

test('batch normalizes top-level separators without changing literals, IRIs or comments', async () => {
  const statements = [
    'PREFIX ex: <urn:>\nINSERT DATA { ex:s ex:p """line; # comment\nline"""; ex:q <urn:;#iri> } ; # ; ignored',
    String.raw`DELETE DATA { ex:s ex:p ex:a\;b ; ex:q 'it\'s; okay' } # trailing comment;`,
    'DELETE { ?s ?p ?v } WHERE { ?s ?p ?v FILTER(?v < 3) }',
  ];
  const seen = [];
  const ds = dataset(async (request) => {
    seen.push(await request.text());
    return noContent();
  });
  await ds.batch(statements);
  assert.deepEqual(seen, [
    statements[0].replace('} ; #', '}  #') + '\n;\n' + statements.slice(1).join('\n;\n'),
  ]);
  await ds.update(`${insert}; ${remove}`);
  assert.equal(seen[1], `${insert}; ${remove}`);
});

test('batch rejects empty, incomplete and multiple statements before dispatch', async () => {
  const ds = dataset(() => assert.fail('Invalid batch reached the network'));
  for (const statements of [
    [],
    ['', insert],
    ['# a comment', insert],
    ['PREFIX ex: <urn:>'],
    ['PREFIX a;bad: <urn:> INSERT DATA {}'],
    ['PREFIX a.: <urn:> INSERT DATA {}'],
    [insert + '; ' + remove],
    [insert + ';;'],
    ['INSERT DATA {', '}'],
    ['INSERT DATA { <urn:s> <urn:p> "open }'],
    [insert, null],
    Array(1),
  ])
    await assert.rejects(ds.batch(statements), InvalidInputError);
  await assert.rejects(
    ds.batch([insert, 'BASE <urn:base:> DELETE DATA {}']),
    (error) => error instanceof UnsupportedError && error.details.statement === 2,
  );
  await assert.rejects(ds.previewUpdate(insert, { changes: 10_001 }), InvalidInputError);
});

test('a generic endpoint receives one request with each statement prologue in place', async () => {
  const received = [];
  const ds = SparklesClient.endpoint('https://example.test/query', {
    updateUrl: 'https://example.test/update',
    fetch: async (request) => {
      received.push(await request.text());
      return noContent();
    },
  });
  await ds.batch([insert, 'PREFIX ex: <urn:> DELETE DATA { ex:s ex:p "é" }']);
  assert.deepEqual(received, [`${insert}\n;\nPREFIX ex: <urn:> DELETE DATA { ex:s ex:p "é" }`]);
  await assert.rejects(ds.batch([insert + String.raw` \u003b ` + remove]), InvalidInputError);
  await assert.rejects(ds.batch([insert + String.raw`\u003b`]), InvalidInputError);
  assert.equal(received.length, 1);
});

test('generic batches preserve contextual Unicode escapes in both overloads', async () => {
  const received = [];
  const endpoint = SparklesClient.endpoint('https://example.test/query', {
    updateUrl: 'https://example.test/update',
    fetch: async (request) => {
      received.push(await request.text());
      return noContent();
    },
  });
  const statements = [
    String.raw`INSERT DATA { <urn:s> <urn:p> "\u0022" }`,
    String.raw`INSERT DATA { <urn:s> <urn:p> "\u0022} ;" }`,
  ];
  for (const statement of statements) {
    await endpoint.batch([statement]);
    await endpoint.batch((batch) => batch.update(statement));
  }
  const withUnchangedBoundaries = [
    String.raw`INSERT DATA { <urn:a> <urn:p> "\U0001F600" }`,
    String.raw`INSERT DATA { <urn:b> <urn:p> "\u0061" }`,
  ];
  for (const pair of [statements, withUnchangedBoundaries]) {
    await endpoint.batch(pair);
    await endpoint.batch((batch) => pair.forEach((statement) => batch.update(statement)));
  }
  const escapedBoundary = String.raw`INSERT DATA { <urn:s> <urn:p> "x" \u007d \u003b DELETE DATA \u007b }`;
  await assert.rejects(endpoint.batch([escapedBoundary]), InvalidInputError);
  assert.deepEqual(received, [
    ...statements.flatMap((statement) => [statement, statement]),
    ...[statements, withUnchangedBoundaries].flatMap((pair) => Array(2).fill(pair.join('\n;\n'))),
  ]);
});

test('generic batches reject changed operation boundaries after assembling Unicode escapes', async () => {
  let calls = 0;
  const endpoint = SparklesClient.endpoint('https://example.test/query', {
    updateUrl: 'https://example.test/update',
    fetch: async () => {
      calls++;
      return noContent();
    },
  });
  // After global expansion the first entry opens a long string that closes in the second.
  for (const extra of ['', 'INSERT DATA { <urn:extra> <urn:p> 2 } ; ']) {
    const statements = [
      String.raw`INSERT DATA { <urn:a> <urn:p> "x\u0022 } ; ${extra}INSERT DATA { <urn:b> <urn:p> \u0022\u0022" }`,
      String.raw`INSERT DATA { <urn:c> <urn:p> "\u0022\u0022 } # " }`,
    ];
    await assert.rejects(endpoint.batch(statements), InvalidInputError);
    await assert.rejects(
      endpoint.batch((batch) => statements.forEach((statement) => batch.update(statement))),
      InvalidInputError,
    );
  }
  assert.equal(calls, 0);
});

test('batch POSTs refuse Fetch redirects in both overloads', async () => {
  const firstHop = [];
  const secondHop = [];
  const fetch = async (request) => {
    const body = await request.text();
    firstHop.push(body);
    if (request.redirect === 'error') throw new TypeError('Redirect refused');
    secondHop.push(body);
    return noContent();
  };
  const ds = dataset(fetch);
  const plain = SparklesClient.endpoint('https://example.test/query', {
    updateUrl: 'https://example.test/update',
    fetch,
  });
  await assert.rejects(ds.batch([insert]), /Redirect refused/);
  await assert.rejects(
    plain.batch((batch) => batch.update(insert)),
    /Redirect refused/,
  );
  assert.deepEqual(firstHop, [insert, insert]);
  assert.deepEqual(secondHop, []);
});

test('a runtime middle refusal reaches the caller from the single batch request', async () => {
  const requests = [];
  const ds = dataset(async (request) => {
    const body = await request.text();
    requests.push(body);
    assert.equal(body, [insert, unsupportedLoad, remove].join('\n;\n'));
    return Response.json({ code: 'guard', error: 'middle operation refused' }, { status: 422 });
  });
  await assert.rejects(ds.batch([insert, unsupportedLoad, remove]), WriteRejectedError);
  assert.equal(requests.length, 1);
});

test('promise and thenable collectors reject without dispatch or unhandled rejections', async () => {
  const ds = dataset(() => assert.fail('An asynchronous batch reached the network'));
  await assert.rejects(
    ds.batch(async (batch) => {
      batch.update(insert);
      await Promise.resolve();
      batch.update(remove);
      throw new Error('rejected callback');
    }),
    UnsupportedError,
  );
  await assert.rejects(
    ds.batch((batch) => {
      batch.update(insert);
      return {
        then(_resolve, reject) {
          reject(new Error('rejected thenable'));
        },
      };
    }),
    UnsupportedError,
  );
});

test('a payload refusal reports the actual batch request size and statement count', async () => {
  let requestBytes;
  const ds = dataset(async (request) => {
    requestBytes = (await request.arrayBuffer()).byteLength;
    return Response.json({ code: 'body-budget', error: 'request too large' }, { status: 413 });
  });
  await assert.rejects(
    ds.batch([insert, remove], { prefixes: { ex: 'urn:example:' } }),
    (error) =>
      error instanceof BudgetExceededError &&
      error.details.status === 413 &&
      error.details.code === 'body-budget' &&
      error.details.statements === 2 &&
      error.details.requestBytes === requestBytes,
  );
});

test('both batch overloads bound the final UTF-8 request including declarations and separators', async () => {
  const bodies = [];
  const ds = dataset(async (request) => {
    bodies.push(await request.text());
    return noContent();
  });
  const body = 'PREFIX ex: <urn:>\n' + insert + '\n;\n' + remove;
  const bytes = Buffer.byteLength(body);
  const options = { prefixes: { ex: 'urn:' } };
  for (const input of [
    [insert + ';', remove],
    (batch) => {
      batch.update(insert);
      batch.update(remove);
    },
  ]) {
    await assert.rejects(
      ds.batch(input, { ...options, maxRequestBytes: bytes - 1 }),
      (e) =>
        e instanceof BudgetExceededError &&
        e.details.requestBytes === bytes &&
        e.details.statements === 2,
    );
    await assert.rejects(ds.batch(input, { maxRequestBytes: -1 }), InvalidInputError);
    await ds.batch(input, { ...options, maxRequestBytes: bytes });
  }
  assert.deepEqual(bodies, [body, body]);
});

test('write redirects never resubmit updates, graph writes or generated API calls', async () => {
  const calls = [];
  let status;
  const server = createServer((request, response) => {
    request.resume();
    calls.push([request.method, request.url]);
    if (request.url === '/redirected') response.writeHead(204);
    else response.writeHead(status, { location: '/redirected' });
    response.end();
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const client = new SparklesClient(`http://127.0.0.1:${server.address().port}`);
    const ds = client.dataset('wiki');
    for (status of [307, 308]) {
      for (const send of [
        () => ds.update(insert),
        () => ds.graphs.put(undefined, '<urn:s> <urn:p> 1 .'),
        () => ds.graphs.post(undefined, '<urn:s> <urn:p> 1 .'),
        () => ds.graphs.delete(undefined),
        () => client.api.DELETE('/api/v1/datasets/{ds}', { params: { path: { ds: 'wiki' } } }),
      ]) {
        calls.length = 0;
        const failure = await send().catch((error) => error);
        assert.equal(calls.length, 1, JSON.stringify(calls));
        assert.match(failure.message, /redirect/i);
        assert.equal(failure.details.status, status);
        assert.equal(failure.details.retryable, false);
        assert.equal(failure.details.writeOutcome, 'unknown');
      }
    }
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
});

test('query POSTs keep Fetch redirects and opaque write redirects fail closed', async () => {
  const modes = [];
  const ds = endpoint(async (request) => {
    modes.push(request.redirect);
    if (request.headers.get('content-type') === 'application/sparql-query')
      return Response.json({ head: {}, boolean: true });
    // Browsers hide both the status and Location of a manual redirect.
    return Object.defineProperty(Response.error(), 'type', { value: 'opaqueredirect' });
  });
  assert.equal(await ds.ask('ASK {}'), true);
  await assert.rejects(ds.update(insert), /redirect/i);
  assert.deepEqual(modes, ['follow', 'manual']);
});
