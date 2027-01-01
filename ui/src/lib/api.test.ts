import { afterEach, describe, expect, it, vi } from 'vitest';
import * as api from './api';

type Call = { url: string; init: RequestInit };

/** Replace fetch with a stub answering `respond(url, init)`; records the calls. */
function stubFetch(respond: (url: string, init: RequestInit) => Response | Promise<Response>) {
  const calls: Call[] = [];
  vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
    calls.push({ url, init });
    return respond(url, init);
  });
  return calls;
}

const jsonResponse = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

afterEach(() => vi.unstubAllGlobals());

describe('errors', () => {
  it('parses the JSON error body with position', async () => {
    stubFetch(() =>
      jsonResponse({ error: 'Parse error', detail: 'unexpected }', line: 3, column: 7 }, 400),
    );
    const e = await api.query('ds', 'SELECT').catch((x) => x);
    expect(e).toBeInstanceOf(api.ApiError);
    expect(e.status).toBe(400);
    expect(e.message).toBe('Parse error');
    expect(e.line).toBe(3);
    expect(e.column).toBe(7);
    expect(api.errorMessage(e)).toBe('Parse error: unexpected }');
  });

  it('falls back to the status and body text', async () => {
    stubFetch(() => new Response('Service Unavailable', { status: 503 }));
    const e = await api.serverInfo().catch((x) => x);
    expect(e.status).toBe(503);
    expect(e.message).toBe('503 Service Unavailable');
  });

  it('reports network failures as status 0 but passes aborts through', async () => {
    stubFetch(() => Promise.reject(new TypeError('fetch failed')));
    const e = await api.listDatasets().catch((x) => x);
    expect(e.status).toBe(0);
    expect(api.errorMessage(e)).toContain('Cannot reach the Sparkles server');

    stubFetch(() => Promise.reject(new DOMException('aborted', 'AbortError')));
    const a = await api.listDatasets().catch((x) => x);
    expect(a).toBeInstanceOf(DOMException);
  });

  it('errorMessage does not repeat an identical detail', () => {
    expect(api.errorMessage(new api.ApiError(500, 'boom', { detail: 'boom' }))).toBe('boom');
    expect(api.errorMessage(new Error('plain'))).toBe('plain');
    expect(api.errorMessage('text')).toBe('text');
  });
});

it('asks for the server information anew with a maximum age of 0', async () => {
  let version = 0;
  const calls = stubFetch(() => jsonResponse({ version: String(++version) }));
  const read = async (maxAgeMs?: number) => (await api.cachedServerInfo(maxAgeMs)).version;
  const first = await read(0);
  expect(await read()).toBe(first);
  // in the same millisecond as well, and later callers share the new answer
  const again = await read(0);
  expect(again).not.toBe(first);
  expect(await read()).toBe(again);
  expect(calls).toHaveLength(2);
});

describe('format', () => {
  it('posts the text, language and cursor and returns the result', async () => {
    const result = {
      text: 'ASK {}',
      changed: false,
      language: 'sparql',
      cursorOffset: 3,
      warnings: [],
    };
    const calls = stubFetch(() => jsonResponse(result));
    const r = await api.format({ text: 'ASK {}', language: 'sparql', cursorOffset: 3 });
    expect(r).toEqual(result);
    expect(calls[0].url).toBe('/api/v1/tools/format');
    expect(calls[0].init.method).toBe('POST');
    expect(JSON.parse(String(calls[0].init.body))).toEqual({
      text: 'ASK {}',
      language: 'sparql',
      cursorOffset: 3,
    });
  });

  it('throws syntax errors with their code and position', async () => {
    stubFetch(() =>
      jsonResponse(
        {
          error: 'SPARQL syntax error at line 1, column 11: expected …',
          code: 'syntax',
          language: 'sparql',
          line: 1,
          column: 11,
          requestId: 'r1',
        },
        400,
      ),
    );
    const e = await api.format({ text: 'select * {' }).catch((x) => x);
    expect(e).toBeInstanceOf(api.ApiError);
    expect(e.code).toBe('syntax');
    expect(e.line).toBe(1);
    expect(e.column).toBe(11);
  });
});

describe('query', () => {
  it('encodes the dataset and options and strips ?-prefixed variable names', async () => {
    const calls = stubFetch(() =>
      jsonResponse({ queryType: 'SELECT', vars: ['?s', '$o'], rows: [] }),
    );
    const r = await api.query('my ds', 'SELECT ?s ?o {}', {
      send: 10,
      reasoning: false,
      nocache: true,
    });
    expect(calls[0].url).toBe('/my%20ds/sparql?nocache=true&send=10&reasoning=false');
    expect((calls[0].init.headers as Record<string, string>).Accept).toBe(api.SPARKLES_JSON);
    expect(r.vars).toEqual(['s', 'o']);
    expect(r.meta.totalRows).toBe(0);
  });

  it('passes the reading of errors in aggregates', async () => {
    const calls = stubFetch(() => jsonResponse({ queryType: 'SELECT', vars: [], rows: [] }));
    await api.query('ds', 'SELECT * {}', { aggregateErrors: 'sparkles' });
    expect(calls[0].url).toContain('aggregate-errors=sparkles');
  });

  it('sends a query-time mode with its profile and reads what it derived', async () => {
    const calls = stubFetch(() => {
      const r = jsonResponse({ queryType: 'SELECT', vars: ['x'], rows: [] });
      r.headers.set('Sparkles-Reasoning', 'demand; derived=48211; tables=3; cached=2');
      return r;
    });
    const r = await api.query('ds', 'SELECT ?x {}', {
      reasoning: 'demand',
      reasoningProfile: 'owl-rl',
    });
    expect(calls[0].url).toBe('/ds/sparql?reasoning=demand&reasoningProfile=owl-rl');
    expect(r.derivation).toEqual({ mode: 'demand', derived: 48211, tables: 3, cached: 2 });
    // a profile goes only with demand and auto
    await api.query('ds', 'SELECT ?x {}', { reasoning: 'materialized', reasoningProfile: 'rdfs' });
    expect(calls[1].url).toBe('/ds/sparql?reasoning=materialized');
    expect(api.parseReasoningHeader('auto; derived=0; tables=1; cached=1')).toEqual({
      mode: 'auto',
      derived: 0,
      tables: 1,
      cached: 1,
    });
    expect(api.parseReasoningHeader('materialized')).toBeUndefined();
    expect(api.parseReasoningHeader(null)).toBeUndefined();
  });

  it('leaves the mode to the server when asked, and names any other mode', async () => {
    const calls = stubFetch(() => jsonResponse({ queryType: 'SELECT', vars: [], rows: [] }));
    await api.query('ds', 'SELECT * {}', { send: 5, execution: 'server' });
    expect(calls[0].url).toBe('/ds/sparql?send=5');
    await api.query('ds', 'SELECT * {}', { execution: 'auto' });
    expect(calls[1].url).toBe('/ds/sparql?execution=auto');
    await api.runStoredQuery('ds', 'q', {}, { execution: 'server' });
    expect(calls[2].url).toBe('/api/v1/datasets/ds/stored-queries/q/run?at=head');
    await api.runStoredQuery('ds', 'q', {});
    expect(calls[3].url).toBe('/api/v1/datasets/ds/stored-queries/q/run?at=head');
  });

  it('reads a streamed answer that stopped at the row limit as one with no total', async () => {
    // the shape `write_cursor_native_json` writes when `send` cut a streamed answer
    stubFetch(() =>
      jsonResponse({
        queryType: 'SELECT',
        vars: ['s'],
        rows: [[{ type: 'uri', value: 'urn:a' }]],
        meta: {
          totalRows: null,
          sentRows: 1,
          status: 'stopped',
          timing: { parseMs: 0, planMs: 0, execMs: 0, serializeMs: 0, totalMs: 0 },
          plan: {
            operator: { operator: 'Scan', description: '', columns: ['s'], children: [] },
            materializes: false,
            fullInputBeforeOutput: false,
            growingState: false,
            complete: true,
            reason: null,
            children: [],
          },
        },
      }),
    );
    const r = await api.query('ds', 'SELECT ?s {}', { send: 1, execution: 'server' });
    expect(r.meta.totalRows).toBeNull();
    expect(api.totalUnknown(r.meta)).toBe(true);
    expect(api.totalUnknown({ totalRows: 4, status: 'complete' })).toBe(false);
    expect(api.totalUnknown({ totalRows: 4 })).toBe(false);
    // a stopped stream has no total even if a server sent one
    expect(api.totalUnknown({ totalRows: 1, status: 'stopped' })).toBe(true);
  });

  it('keeps mixed quads in wire order and preserves the eager split', () => {
    const t = (v: string): api.Term => ({ type: 'uri', value: v });
    const named = [t('s2'), t('p'), t('o'), t('g')] as [api.Term, api.Term, api.Term, api.Term];
    const r = api.normalizeResult({
      queryType: 'CONSTRUCT',
      triples: [],
      quads: [named, [t('s1'), t('p'), t('o'), null]],
      meta: { totalRows: null, sentRows: 2, status: 'stopped' } as never,
    });
    expect(r.triples).toEqual([]);
    expect(r.quads).toEqual([named, [t('s1'), t('p'), t('o'), null]]);
    // an eager answer's triples and named-graph quads stay as they are
    const e = api.normalizeResult({
      queryType: 'CONSTRUCT',
      triples: [[t('a'), t('p'), t('o')]],
      quads: [named],
      meta: { totalRows: 2, sentRows: 2 } as never,
    });
    expect(e.triples).toEqual([[t('a'), t('p'), t('o')]]);
    expect(e.quads).toEqual([named]);
  });

  it('downloads leave the execution mode to the server', async () => {
    const calls = stubFetch(() => new Response('s\n<urn:a>\n'));
    await api.queryRaw('ds', 'SELECT ?s {}', 'text/tab-separated-values');
    expect(calls[0].url).toBe('/ds/sparql');
  });

  it('a response cut off partway is an error, not a shorter answer', async () => {
    // A server that fails after a streamed answer has started aborts the transfer, so
    // the body ends in an error after rows that are each well formed.
    const cut = (first: string) =>
      new Response(
        new ReadableStream<Uint8Array>({
          start(c) {
            c.enqueue(new TextEncoder().encode(first));
            c.error(new TypeError('terminated'));
          },
        }),
        { headers: { 'Content-Type': 'text/tab-separated-values' } },
      );
    stubFetch(() => cut('?s\n<urn:a>\n'));
    await expect(api.queryRaw('ds', 'SELECT ?s {}', 'text/tab-separated-values')).rejects.toThrow(
      'terminated',
    );
    stubFetch(() => cut('{"queryType":"SELECT","vars":["s"],"rows":[[{"type":"uri"'));
    await expect(api.query('ds', 'SELECT ?s {}')).rejects.toThrow();
  });

  it('select maps rows to objects with undefined for unbound', async () => {
    stubFetch(() =>
      jsonResponse({
        queryType: 'SELECT',
        vars: ['s', 'o'],
        rows: [[{ type: 'uri', value: 'http://a' }, null]],
      }),
    );
    expect(await api.select('ds', 'SELECT * {}')).toEqual([
      { s: { type: 'uri', value: 'http://a' }, o: undefined },
    ]);
  });

  it('update returns counts, or null for a non-JSON body', async () => {
    stubFetch(() => jsonResponse({ inserted: 2, deleted: 1, operations: 1 }));
    expect(await api.update('ds', 'INSERT DATA {}')).toMatchObject({ inserted: 2, deleted: 1 });
    stubFetch(() => new Response('<html>ok</html>'));
    expect(await api.update('ds', 'INSERT DATA {}')).toBeNull();
  });

  it('update asks for a receipt and returns it', async () => {
    const commit = {
      seq: 42,
      parent: 41,
      ref: 'commit:42',
      timestamp: '2026-09-30T16:10:15.821Z',
      kind: 'update',
      inserted: 2,
      deleted: 0,
      quads: 182,
      generation: 'gen-0002',
      bulk: false,
      exact: true,
    };
    const calls = stubFetch(() =>
      jsonResponse({
        inserted: 2,
        deleted: 0,
        operations: 1,
        dataset: 'ds',
        datasetId: 'f436',
        committed: true,
        commit,
      }),
    );
    const r = await api.update('ds', 'INSERT DATA {}');
    expect(calls[0].url).toBe('/ds/update?receipt=true');
    expect(r?.receipt).toEqual({ dataset: 'ds', datasetId: 'f436', committed: true, commit });
    // no receipt members (older server): none reported
    stubFetch(() => jsonResponse({ inserted: 0, deleted: 0, operations: 1 }));
    expect((await api.update('ds', 'INSERT DATA {}'))?.receipt).toBeUndefined();
  });

  it('rejects invalid JSON from a JSON endpoint (schema)', async () => {
    stubFetch(() => new Response('{nope'));
    const e = await api.schemaSummary('ds').catch((x) => x);
    expect(e.message).toBe('Server returned invalid JSON');
  });

  it('rejects invalid JSON from a JSON endpoint', async () => {
    stubFetch(() => new Response('{nope'));
    const e = await api.serverInfo().catch((x) => x);
    expect(e.message).toBe('Server returned invalid JSON');
  });
});

describe('schema', () => {
  /** A fake schema server: `items` classes in pages of `limit`; `version` can change. */
  function fakeSchema(items: string[], limit: number) {
    const state = { version: 1, served: new Set<number>([]) };
    const page = (after: number, v: number) => {
      const slice = items.slice(after, after + limit);
      const end = after + slice.length;
      return {
        items: slice.map((iri) => ({ iri })),
        total: items.length,
        next: end < items.length ? `${v}:${end}` : null,
      };
    };
    const calls = stubFetch((url) => {
      const u = new URL(url, 'http://x');
      const cursor = u.searchParams.get('cursor');
      if (!cursor) {
        state.served.add(state.version);
        return jsonResponse({
          schemaFormat: 1,
          snapshot: { version: state.version },
          classes: page(0, state.version),
          predicates: { items: [{ iri: 'p' }], total: 1, next: null },
        });
      }
      const [v, after] = cursor.split(':').map(Number);
      if (v !== state.version) return jsonResponse({ error: 'snapshot changed' }, 409);
      return jsonResponse(page(after, v));
    });
    return { state, calls };
  }

  it('follows next until the lists are complete', async () => {
    const items = Array.from({ length: 7 }, (_, i) => `c${i}`);
    const { calls } = fakeSchema(items, 3);
    const s = await api.schema('my ds', { graph: 'union', reasoning: false, limit: 3 });
    expect(s.classes.items.map((c) => c.iri)).toEqual(items);
    expect(s.classes.next).toBeNull();
    expect(s.predicates.items).toHaveLength(1);
    expect(calls.map((c) => c.url)).toEqual([
      '/api/v1/datasets/my%20ds/schema?graph=union&reasoning=false&limit=3',
      '/api/v1/datasets/my%20ds/schema/classes?graph=union&reasoning=false&limit=3&cursor=1%3A3',
      '/api/v1/datasets/my%20ds/schema/classes?graph=union&reasoning=false&limit=3&cursor=1%3A6',
    ]);
  });

  // The snapshot changes between pages and the server no longer holds the old report:
  // start over rather than mixing pages of two snapshots.
  it('restarts from the first page on 409', async () => {
    const { state } = fakeSchema(['a', 'b', 'c'], 2);
    const fake = globalThis.fetch;
    let n = 0;
    vi.stubGlobal('fetch', async (url: string, init?: RequestInit) => {
      const r = await fake(url, init);
      if (n++ === 0) state.version = 2; // a write lands after the first page
      return r;
    });
    const s = await api.schema('ds');
    expect(s.snapshot.version).toBe(2);
    expect(s.classes.items.map((c) => c.iri)).toEqual(['a', 'b', 'c']);
    expect([...state.served]).toEqual([1, 2]);
  });

  it('gives up after the allowed attempts', async () => {
    stubFetch((url) =>
      url.includes('cursor')
        ? jsonResponse({ error: 'snapshot changed' }, 409)
        : jsonResponse({
            snapshot: { version: 1 },
            classes: { items: [], total: 1, next: 'x' },
            predicates: { items: [], total: 0, next: null },
          }),
    );
    const e = await api.schema('ds', {}, 2).catch((x) => x);
    expect(e).toBeInstanceOf(api.ApiError);
    expect(e.status).toBe(409);
  });

  it('does not retry other errors', async () => {
    const calls = stubFetch(() => jsonResponse({ error: 'no such graph' }, 404));
    const e = await api.schema('ds', { graph: 'http://ex.org/g' }).catch((x) => x);
    expect(e.status).toBe(404);
    expect(calls).toHaveLength(1);
  });
});

describe('commits and full-text admin', () => {
  it('pages the commit catalog with before= and limit=', async () => {
    const calls = stubFetch(() =>
      jsonResponse({ head: 3, firstRetained: 0, complete: true, commits: [], next: null }),
    );
    await api.commits('my ds', { before: 20, limit: 25 });
    expect(calls[0].url).toBe('/api/v1/datasets/my%20ds/commits?limit=25&before=20');
    await api.commits('ds');
    expect(calls[1].url).toBe('/api/v1/datasets/ds/commits');
  });

  it('reads the text status, null when disabled', async () => {
    stubFetch(() => jsonResponse({ enabled: false }));
    expect(await api.textStatus('ds')).toBeNull();
    stubFetch(() => jsonResponse({ enabled: true, state: 'ready', docs: 3 }));
    expect(await api.textStatus('ds')).toMatchObject({ state: 'ready', docs: 3 });
    for (const state of ['rebuilding', 'failed'] as const) {
      stubFetch(() => jsonResponse({ enabled: true, state, docs: 0, message: state }));
      expect(await api.textStatus('ds')).toMatchObject({ state, message: state });
    }
    stubFetch(() => jsonResponse({ error: 'built without full-text search' }, 501));
    const e = await api.textStatus('ds').catch((x) => x);
    expect(e.status).toBe(501);
  });

  it('enables with PUT and a JSON config, rebuilds with POST', async () => {
    const calls = stubFetch(() =>
      jsonResponse({ id: '1', kind: 'text-rebuild', state: 'running' }, 202),
    );
    const t = await api.enableText('ds', { predicates: ['http://ex/label'] });
    expect(t.kind).toBe('text-rebuild');
    expect(calls[0].init.method).toBe('PUT');
    expect(JSON.parse(String(calls[0].init.body))).toEqual({ predicates: ['http://ex/label'] });
    await api.rebuildText('ds');
    expect(calls[1].url).toBe('/api/v1/datasets/ds/indexes/text/rebuild');
    expect(calls[1].init.method).toBe('POST');
  });

  it('extracts receipts only from bodies that have them', () => {
    expect(api.receiptOf({ count: 3 })).toBeUndefined();
    expect(api.receiptOf({ committed: true, commit: 'x' })).toBeUndefined();
    expect(
      api.receiptOf({ committed: false, dataset: 'd', datasetId: 'i', commit: { seq: 4 } })?.commit
        .seq,
    ).toBe(4);
  });
});

describe('CSRF', () => {
  afterEach(() =>
    api.setAuthHooks({ csrf: () => undefined, unauthorized: () => {}, ready: async () => {} }),
  );

  it('an unsafe request made before the caller is known waits for its CSRF token', async () => {
    let token: string | undefined;
    let loaded!: () => void;
    const whoami = new Promise<void>((r) => (loaded = r));
    api.setAuthHooks({ csrf: () => token, ready: () => whoami });
    const calls = stubFetch(() => jsonResponse({ head: { vars: [] }, results: { bindings: [] } }));

    const q = api.query('ds', 'SELECT * WHERE { ?s ?p ?o }');
    await new Promise((r) => setTimeout(r, 0));
    expect(calls).toHaveLength(0);
    token = 'csrf-1';
    loaded();
    await q;
    expect(new Headers(calls[0].init.headers).get('X-Sparkles-CSRF')).toBe('csrf-1');
  });

  it('safe requests do not wait', async () => {
    api.setAuthHooks({ ready: () => new Promise(() => {}) });
    const calls = stubFetch(() => new Response('2026-01-01T00:00:00Z'));
    await api.ping();
    expect(calls).toHaveLength(1);
  });
});

describe('shex', () => {
  it('posts the envelope with the options as parameters', async () => {
    const report: api.ShexReport = {
      conforms: true,
      counts: { conformant: 1, nonconformant: 0 },
      results: [],
      warnings: [],
      millis: 1,
    };
    const calls = stubFetch(() => jsonResponse(report));
    const r = await api.shex('my ds', 'ex:S {}', '{FOCUS a ex:C}@ex:S', {
      graph: 'union',
      reasoning: false,
      onlyNonconformant: true,
    });
    expect(r.counts.conformant).toBe(1);
    const u = new URL(calls[0].url, 'http://x');
    expect(u.pathname).toBe('/api/v1/datasets/my%20ds/validation/shex');
    expect(u.searchParams.get('graph')).toBe('union');
    expect(u.searchParams.get('reasoning')).toBe('false');
    expect(u.searchParams.get('results')).toBe('nonconformant');
    expect(u.searchParams.get('format')).toBeNull();
    expect(JSON.parse(String(calls[0].init.body))).toEqual({
      schema: 'ex:S {}',
      map: '{FOCUS a ex:C}@ex:S',
    });
  });

  it('asks for other formats by name', async () => {
    const calls = stubFetch(() => jsonResponse([]));
    await api.shexRaw('ds', 's', 'm', 'shapemap');
    expect(new URL(calls[0].url, 'http://x').searchParams.get('format')).toBe('shapemap');
  });
});

describe('workbench downloads', () => {
  const source = {
    'Sparkles-Dataset-Id': 'dataset',
    'Sparkles-Branch': 'review',
    'Sparkles-Branch-Id': 'review-id',
    'Sparkles-Graph-Scope': 'union=false',
    'Sparkles-Commit': '41',
  };
  const answer = { queryType: 'SELECT', vars: ['s'], rows: [[{ type: 'uri', value: 'urn:a' }]] };
  const native = (headers: Record<string, string>) =>
    new Response(JSON.stringify(answer), { headers });

  it('pins the effective text, branch, options and resolved commit while removing only send', async () => {
    const full = [...answer.rows, [{ type: 'uri', value: 'urn:b' }]];
    let head = 41;
    let target = 'ds@review';
    let text = 'PREFIX ex: <urn:> SELECT ?s WHERE { ?s ex:p ?o }';
    const opts: api.QueryOptions = {
      send: 1,
      at: 'snapshot:old',
      reasoning: 'demand',
      reasoningProfile: 'rdfs',
      execution: 'auto',
      nocache: true,
    };
    const calls = stubFetch((url, init) => {
      if (new Headers(init.headers).get('Accept') === api.SPARKLES_JSON) return native(source);
      const at = new URL(url, 'https://example.org').searchParams.get('at');
      return new Response(JSON.stringify(at === 'commit:41' ? full : [[head]]), {
        headers: source,
      });
    });
    const run = await api.queryWithReplay(target, text, opts);
    head++;
    target = 'ds@main';
    text = 'PREFIX ex: <urn:new:> ASK {}';
    opts.reasoning = false;
    const blob = await run.replay!.download('application/json');
    expect(JSON.parse(await blob.text())).toEqual(full);
    expect(calls[1].init.body).toBe(calls[0].init.body);
    expect(calls[1].init.body).not.toBe(text);
    expect(calls[1].url).toBe(
      '/ds@review/sparql?at=commit%3A41&nocache=true&execution=auto&reasoning=demand&reasoningProfile=rdfs',
    );
    expect(calls[1].url).not.toContain(target);
  });

  it('replays the exact repeated protocol selectors even after the options change', async () => {
    const defaultGraphUris = ['urn:one?a=1&b=2', 'urn:two'];
    const namedGraphUris = ['urn:n1', 'urn:n2#graph'];
    const calls = stubFetch(() => native(source));
    const pending = api.queryWithReplay('ds@review', 'SELECT * {}', {
      defaultGraphUris,
      namedGraphUris,
    });
    defaultGraphUris.pop();
    namedGraphUris.reverse();
    const run = await pending;
    await run.replay!.download('text/csv');
    expect(calls).toHaveLength(2);
    for (const { url } of calls) {
      const params = new URL(url, 'https://example.org').searchParams;
      expect(params.getAll('default-graph-uri')).toEqual(['urn:one?a=1&b=2', 'urn:two']);
      expect(params.getAll('named-graph-uri')).toEqual(['urn:n1', 'urn:n2#graph']);
    }
  });

  it('asks for a read receipt on the run and not on its replays', async () => {
    const readReceipt = { version: 1, commit: 41 };
    const body = { ...answer, meta: { readReceipt } };
    const calls = stubFetch(() => new Response(JSON.stringify(body), { headers: source }));
    const run = await api.queryWithReplay('ds@review', 'SELECT * {}', { receipt: true });
    expect(calls[0].url).toContain('receipt=true');
    expect(run.result.meta.readReceipt).toEqual(readReceipt);
    await run.replay!.download('text/csv');
    expect(calls[1].url).not.toContain('receipt');
  });

  it('cancels an export when union-default-graph changes at the same commit', async () => {
    const changed = native({ ...source, 'Sparkles-Graph-Scope': 'union=true' });
    stubFetch((url) => (url.includes('at=') ? changed : native(source)));
    const run = await api.queryWithReplay('ds@review', 'SELECT * {}');
    expect(run.result.meta.graphScope).toBe('union=false');
    await expect(run.replay!.download('text/csv')).rejects.toThrow('graph scope');
    expect(changed.bodyUsed).toBe(true);
  });

  it('keeps the received rows but disables replay without graph scope evidence', async () => {
    const headers = new Headers(source);
    headers.delete('Sparkles-Graph-Scope');
    stubFetch(() => new Response(JSON.stringify(answer), { headers }));
    const run = await api.queryWithReplay('ds@review', 'SELECT * {}');
    expect(run.result.rows).toEqual(answer.rows);
    expect(run.replay).toBeUndefined();
    expect(run.identityConflict).toBeUndefined();
  });

  it('keeps stored bindings in the POST body and pins the version actually executed', async () => {
    const stored = {
      name: 'people',
      version: 7,
      digest: 'original',
      values: { person: 'private & value' },
    };
    let current = '8';
    const calls = stubFetch((url) => {
      const version = new URL(url, 'https://example.org').searchParams.get('version') ?? current;
      return native({
        ...source,
        'Sparkles-Query-Version': version,
        'Sparkles-Query-Digest': 'original',
      });
    });
    const pending = api.queryWithReplay('ds@review', stored, { send: 1, execution: 'server' });
    stored.values.person = 'edited';
    stored.version = 8;
    stored.digest = 'edited';
    const run = await pending;
    expect(calls[0].url).toBe(
      '/api/v1/datasets/ds/stored-queries/people/run?at=head&send=1&version=7&branch=review',
    );
    expect(new Headers(calls[0].init.headers).get('Sparkles-Query-Digest')).toBe('original');
    current = '9';
    await run.replay!.download('text/csv');
    expect(calls[1].url).toBe(
      '/api/v1/datasets/ds/stored-queries/people/run?at=commit%3A41&version=7&branch=review',
    );
    expect(calls[1].init.method).toBe('POST');
    expect(calls[1].init.body).toBe('person=private+%26+value');
    expect(new Headers(calls[1].init.headers).get('Sparkles-Query-Digest')).toBe('original');
    expect(calls[1].init.body).toBe(calls[0].init.body);
    expect(new Headers(calls[1].init.headers).get('Accept')).toBe('text/csv');
    const ctl = new AbortController();
    const off = await run.replay!.compareOff({ rows: 1, bytes: 1024 }, ctl.signal);
    expect(off.meta.commit).toBe(41);
    expect(calls[2].init.body).toBe(calls[0].init.body);
    expect(calls[2].url).toBe(
      '/api/v1/datasets/ds/stored-queries/people/run?at=commit%3A41&version=7&send=1&reasoning=false&branch=review',
    );
    expect(calls[2].init.signal).toBe(ctl.signal);
    expect(JSON.stringify(run)).not.toContain('private');
  });

  it.each([...Object.keys(source), 'Sparkles-Query-Version', 'Sparkles-Query-Digest'])(
    'refuses a changed %s',
    async (key) => {
      const headers = {
        ...source,
        'Sparkles-Query-Version': '1',
        'Sparkles-Query-Digest': 'original',
      };
      stubFetch((url) => native(url.includes('version=') ? { ...headers, [key]: '2' } : headers));
      const run = await api.queryWithReplay('ds@review', { name: 'people', values: {} });
      await expect(run.replay!.download('text/csv')).rejects.toThrow('did not confirm');
    },
  );

  it.each(['streaming', 'auto'] as const)(
    'retains graph identity and requests an uncapped %s dataset',
    async (execution) => {
      const t = (value: string) => ({ type: 'uri', value });
      const triple = [t('urn:s'), t('urn:p'), t('urn:o')];
      const named = [...triple, t('urn:g')];
      const body = { triples: [], quads: [named, [...triple, null]] };
      const headers = {
        'Sparkles-Dataset-Id': 'ds-id',
        'Sparkles-Commit': '42',
        'Sparkles-Graph-Scope': 'union=false',
      };
      const calls = stubFetch((url, init) => {
        if (new Headers(init.headers).get('Accept') === 'application/n-quads')
          return new Response('<urn:s> <urn:p> <urn:o> <urn:g> .\n<urn:s> <urn:p> <urn:o> .\n', {
            headers: { ...headers, 'Content-Type': 'application/n-quads; charset=utf-8' },
          });
        return new Response(
          JSON.stringify({
            queryType: 'CONSTRUCT',
            ...body,
            meta: { commit: 42, datasetId: 'ds-id', sentRows: 2, totalRows: 2 },
          }),
          { headers },
        );
      });
      const run = await api.queryWithReplay(
        'ds',
        'CONSTRUCT { GRAPH <urn:g> { ?s ?p ?o } ?s ?p ?o } WHERE { ?s ?p ?o }',
        { execution, send: 2 },
      );
      expect(api.resultLength(run.result)).toBe(2);
      await expect(run.replay!.download('text/turtle')).rejects.toThrow('named graphs');
      expect(calls).toHaveLength(1);
      const blob = await run.replay!.download('application/n-quads');
      expect((await blob.text()).trim().split('\n')).toEqual([
        '<urn:s> <urn:p> <urn:o> <urn:g> .',
        '<urn:s> <urn:p> <urn:o> .',
      ]);
      expect(calls[1].url).toBe(`/ds/sparql?execution=${execution}&at=commit%3A42`);
    },
  );

  it('pins the definition the server resolved even without an initial digest', async () => {
    const calls = stubFetch(() =>
      native({
        ...source,
        'Sparkles-Query-Version': '5',
        'Sparkles-Query-Digest': 'resolved',
      }),
    );
    const run = await api.queryWithReplay('ds@review', { name: 'people', values: {} });
    await run.replay!.download('text/csv');
    expect(new Headers(calls[1].init.headers).get('Sparkles-Query-Digest')).toBe('resolved');
  });

  it('rejects a lossy format substituted for a dataset download', async () => {
    const wrong = new Response('default only', {
      headers: { ...source, 'Content-Type': 'text/turtle' },
    });
    stubFetch((url) =>
      url.includes('at=')
        ? wrong
        : new Response(
            JSON.stringify({
              queryType: 'CONSTRUCT',
              triples: [],
              meta: { sentRows: 0, totalRows: 2 },
            }),
            { headers: source },
          ),
    );
    const run = await api.queryWithReplay('ds@review', 'CONSTRUCT {} WHERE {}');
    await expect(run.replay!.download('application/n-quads')).rejects.toThrow(
      'requested graph format',
    );
    expect(wrong.bodyUsed).toBe(true);
  });

  it('cancels a full download when the server reports DESCRIBE truncation', async () => {
    const partial = new Response('partial', {
      headers: {
        ...source,
        'Content-Type': 'application/n-quads',
        'Sparkles-Describe-Truncated': 'true',
      },
    });
    stubFetch((url) =>
      url.includes('at=')
        ? partial
        : new Response(JSON.stringify({ queryType: 'DESCRIBE', triples: [] }), { headers: source }),
    );
    const run = await api.queryWithReplay('ds@review', 'DESCRIBE <urn:s>');
    await expect(run.replay!.download('application/n-quads')).rejects.toThrow('truncated');
    expect(partial.bodyUsed).toBe(true);
  });

  it('flags contradictory identity even when the replay headers are missing', async () => {
    stubFetch(() => jsonResponse({ ...answer, meta: { commit: 42 } }));
    const run = await api.queryWithReplay('ds@review', 'SELECT * {}', { at: 'commit:41' });
    expect(run.identityConflict).toBe(true);
    expect(run.replay).toBeUndefined();
    expect(run.result.rows).toEqual(answer.rows);
  });

  it('flags a contradictory Sparkles-At even without commit metadata and preserves the answer', async () => {
    stubFetch(() => native({ 'Sparkles-At': 'commit:60' }));
    const run = await api.queryWithReplay('ds@review', 'SELECT * {}', { at: 'commit:59' });
    expect(run.identityConflict).toBe(true);
    expect(run.replay).toBeUndefined();
    expect(run.result).toMatchObject({ ...answer, at: { selector: 'commit:60', commit: null } });
  });

  it('checks Sparkles-At against the served commit on the initial read and replay', async () => {
    stubFetch(() => native({ ...source, 'Sparkles-At': 'commit:42' }));
    const run = await api.queryWithReplay('ds@review', 'SELECT * {}');
    expect(run.identityConflict).toBe(true);
    stubFetch((url) =>
      native(url.includes('at=') ? { ...source, 'Sparkles-At': 'commit:42' } : source),
    );
    const original = await api.queryWithReplay('ds@review', 'SELECT * {}');
    await expect(original.replay!.download('text/csv')).rejects.toThrow('did not confirm');
  });

  it.each([
    ['0041', 'commit:41'],
    ['time:2026-09-30T16:03:11+02:00', 'time:2026-09-30T14:03:11.000Z'],
  ])('accepts the canonical Sparkles-At for %s', async (at, selector) => {
    stubFetch(() => native({ ...source, 'Sparkles-At': selector }));
    const run = await api.queryWithReplay('ds@review', 'SELECT * {}', { at });
    expect(run.identityConflict).toBeUndefined();
    expect(run.replay?.commit).toBe('41');
  });

  it('withholds replay when the branch, revision or native graph scope disagrees', async () => {
    stubFetch(() => native(source));
    for (const ds of ['ds', 'ds@other', 'ds@review']) {
      const run = await api.queryWithReplay(ds, 'SELECT * {}', {
        at: ds === 'ds@review' ? 'commit:42' : 'commit:41',
      });
      expect(run.replay).toBeUndefined();
      expect(run.identityConflict).toBe(true);
    }
    stubFetch(
      () =>
        new Response(JSON.stringify({ ...answer, meta: { graphScope: 'union=true' } }), {
          headers: source,
        }),
    );
    expect((await api.queryWithReplay('ds@review', 'SELECT * {}')).replay).toBeUndefined();
  });

  it('refuses to replay a response with conflicting native and HTTP revision evidence', async () => {
    stubFetch(
      () => new Response(JSON.stringify({ ...answer, meta: { commit: 42 } }), { headers: source }),
    );
    expect((await api.queryWithReplay('ds@review', 'SELECT * {}')).replay).toBeUndefined();
  });

  it('keeps the received result without replay evidence and never retries expired history at head', async () => {
    const calls = stubFetch((url) =>
      url.includes('at=commit') ? jsonResponse({ error: 'expired' }, 410) : native(source),
    );
    const stored = await api.queryWithReplay('ds@review', { name: 'people', values: {} });
    expect(stored.replay).toBeUndefined();
    expect(stored.result.rows).toEqual(answer.rows);
    const run = await api.queryWithReplay('ds@review', 'SELECT * {}');
    await expect(run.replay!.download('text/csv')).rejects.toMatchObject({ status: 410 });
    expect(calls).toHaveLength(3);
  });
});
