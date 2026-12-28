import test from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { SparklesClient, NotFoundError, InvalidInputError, factory } from '../dist/index.js';

const body = {
  head: { vars: ['s', 'x'] },
  results: {
    bindings: [
      {
        s: { type: 'uri', value: 'urn:s' },
        x: { type: 'literal', value: 'héllo', 'xml:lang': 'fr' },
      },
      { s: { type: 'bnode', value: 'b1f' } },
    ],
  },
};
test('SELECT streams UTF-8 JSON split at every byte and releases on early break', async () => {
  let cancelled = false;
  let request;
  const client = new SparklesClient('http://example.test', {
    fetch: async (input, init) => {
      request = new Request(input, init);
      const bytes = new TextEncoder().encode(JSON.stringify(body));
      let at = 0;
      return new Response(
        new ReadableStream({
          pull(c) {
            if (at < bytes.length) c.enqueue(bytes.slice(at, ++at));
            else c.close();
          },
          cancel() {
            cancelled = true;
          },
        }),
        { headers: { 'content-type': 'application/sparql-results+json' } },
      );
    },
  });
  const result = await client.dataset('wiki').select('SELECT ?s ?x WHERE {?s ?p ?x}');
  assert.deepEqual(
    result.variables.map((v) => v.value),
    ['s', 'x'],
  );
  for await (const row of result) {
    assert(row.get('s').equals(factory.namedNode('urn:s')));
    assert.equal(row.get('x').value, 'héllo');
    break;
  }
  assert(cancelled);
  assert.equal(request.method, 'POST');
  assert.equal(request.url, 'http://example.test/wiki/sparql');
});
test('ASK, write receipts and typed admin fetch share authentication', async () => {
  const requests = [];
  const client = new SparklesClient('http://example.test', {
    token: 'secret',
    fetch: async (input, init) => {
      const request = new Request(input, init);
      requests.push(request);
      if (request.url.includes('update'))
        return Response.json({
          inserted: 1,
          deleted: 0,
          receipt: {
            datasetId: 'test',
            committed: true,
            commit: { seq: 1, kind: 'update', inserted: 1, deleted: 0 },
          },
        });
      if (request.url.includes('sparql')) return Response.json({ boolean: true });
      return Response.json({ name: 'wiki', type: 'mem', endpoints: {}, quads: 1 });
    },
  });
  assert(await client.dataset('wiki').ask('ASK {}'));
  const r = await client.dataset('wiki').update('INSERT DATA {}');
  assert.equal(r.receipt.commit.seq, 1n);
  await client.api.GET('/api/v1/datasets/{ds}', { params: { path: { ds: 'wiki' } } });
  assert(requests.every((r) => r.headers.get('authorization') === 'Bearer secret'));
});
test('credentials go only to configured origins and dot dataset names are rejected', async () => {
  const requests = [];
  const fetch = async (input, init) => {
    const request = new Request(input, init);
    requests.push(request);
    return Response.json({ boolean: true });
  };
  const client = new SparklesClient('http://example.test', { token: 'secret', fetch });
  await client.request('http://evil.test/steal');
  await client.request('/api/v1/server/live');
  assert.equal(requests[0].headers.get('authorization'), null);
  assert.equal(requests[1].headers.get('authorization'), 'Bearer secret');
  for (const name of ['.', '..']) assert.throws(() => client.dataset(name), InvalidInputError);
  assert.equal(client.dataset('a/b').name, 'a/b');

  requests.length = 0;
  const plain = SparklesClient.endpoint('http://query.test/sparql', {
    basic: { username: 'u', password: 'p' },
    updateUrl: 'http://update.test/update',
    fetch,
  });
  await plain.ask('ASK {}');
  await plain.update('INSERT DATA {}').catch(() => {});
  assert(requests.length >= 2);
  assert(requests.every((r) => r.headers.get('authorization')?.startsWith('Basic ')));
});
test('404 means NotFound and unsafe updates are never retried', async () => {
  let calls = 0;
  const client = new SparklesClient('http://example.test', {
    fetch: async () => {
      calls++;
      return Response.json({ error: 'missing dataset' }, { status: 404 });
    },
  });
  await assert.rejects(client.dataset('wiki').update('INSERT DATA {}'), NotFoundError);
  assert.equal(calls, 1);
});
test('CONSTRUCT reads N-Quads literals and named graphs', async () => {
  const client = new SparklesClient('http://example.test', {
    fetch: async () =>
      new Response('<urn:s> <urn:p> "x"@en <urn:g> .\n', {
        headers: { 'content-type': 'application/n-quads' },
      }),
  });
  const q = (
    await (
      await client.dataset('wiki').construct('CONSTRUCT {?s ?p ?o} WHERE {?s ?p ?o}')
    ).toArray()
  )[0];
  assert.equal(q.object.language, 'en');
  assert.equal(q.graph.value, 'urn:g');
});
test('a response cut off before its transfer completes rejects instead of looking short', async () => {
  // A Sparkles server that fails after a streamed response has started closes the
  // connection without the final chunk. The rows before the cut are well formed, so only
  // the transfer error tells the caller that the answer is partial.
  const server = createServer((request, response) => {
    const graph = request.headers.accept?.startsWith('application/n-quads');
    response.writeHead(200, {
      'content-type': graph ? 'application/n-quads' : 'application/sparql-results+json',
    });
    response.write(
      graph
        ? '<urn:s> <urn:p> <urn:o> .\n'
        : '{"head":{"vars":["s"]},"results":{"bindings":[{"s":{"type":"uri","value":"urn:s"}}',
    );
    setTimeout(() => response.socket.destroy(), 50);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const base = `http://127.0.0.1:${server.address().port}`;
    const select = await new SparklesClient(base)
      .dataset('wiki')
      .select('SELECT ?s WHERE {?s ?p ?o}');
    await assert.rejects(select.toArray());
    const quads = new SparklesClient(base, {
      fetch: (input, init) => {
        const request = new Request(input, init);
        request.headers.set('accept', 'application/n-quads');
        return fetch(request);
      },
    });
    const graph = await quads.dataset('wiki').construct('CONSTRUCT {?s ?p ?o} WHERE {?s ?p ?o}');
    await assert.rejects(graph.toArray());
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
});
