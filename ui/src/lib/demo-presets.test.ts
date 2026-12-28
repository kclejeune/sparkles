import { readFileSync } from 'node:fs';
import * as oxigraph from 'oxigraph';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { validDatasetName } from './dataset-name';
import type { Whoami } from './auth';
import {
  demoAccess,
  demoContents,
  demoProblem,
  freeDatasetName,
  loadDemo,
  type DemoStep,
  type DemoTarget,
} from './demo-load';
import { DEMO_PRESETS, demoFile, demoPageSearch, demoPreset } from './demo-presets';

const store = (id: string) => {
  const p = demoPreset(id)!;
  const s = new oxigraph.Store();
  s.load(p.payload, { format: p.mediaType });
  return s;
};

const rows = (id: string, title: RegExp) => {
  const q = demoPreset(id)!.queries.find((x) => title.test(x.title))!;
  return (store(id).query(q.query) as Map<string, oxigraph.Term>[]).map((r) =>
    Object.fromEntries([...r].map(([k, v]) => [k, v.value])),
  );
};

describe('the presets', () => {
  it('has the four demos', () => {
    expect(DEMO_PRESETS.map((p) => p.id)).toEqual([
      'ops-demo',
      'docqa-demo',
      'bio-demo',
      'geo-demo',
    ]);
    expect(demoPreset('nothing')).toBeUndefined();
    expect(demoPreset(null)).toBeUndefined();
  });

  describe.each(DEMO_PRESETS)('$id', (p) => {
    it('parses to the quads it states, and says whether it has blank nodes', () => {
      const s = store(p.id);
      expect(s.size).toBe(p.quads);
      const blank = s
        .match()
        .some((q) => q.subject.termType === 'BlankNode' || q.object.termType === 'BlankNode');
      expect(blank).toBe(p.blankNodes);
    });

    it('loads into a dataset of its own name from a file whose extension names the format', async () => {
      expect(validDatasetName(p.id)).toBe(true);
      const file = demoFile(p);
      expect(file.name).toMatch(p.mediaType === 'text/turtle' ? /\.ttl$/ : /\.trig$/);
      expect(file.type).toBe(p.mediaType);
      expect(await file.text()).toBe(p.payload);
    });

    it('has starter queries that parse, a tour and a next page', () => {
      expect(p.queries.length).toBeGreaterThanOrEqual(3);
      expect(new Set(p.queries.map((q) => q.title)).size).toBe(p.queries.length);
      expect(p.tour.length).toBeGreaterThan(0);
      for (const q of p.queries) {
        // Oxigraph parses the queries that call Sparkles services and GeoSPARQL functions,
        // and refuses only to run them
        let error = '';
        try {
          store(p.id).query(q.query.replace('SERVICE', 'SERVICE SILENT'));
        } catch (e) {
          error = String(e);
        }
        expect(error).toMatch(/^$|custom function .* is not supported/);
        if (q.needsText) expect(p.text).toBeDefined();
      }
      const params = new URLSearchParams(demoPageSearch(p.next, 'a b'));
      expect(params.get('ds')).toBe('a b');
      expect(store(p.id).match(oxigraph.namedNode(params.get('iri')!)).length).toBeGreaterThan(0);
    });
  });

  it('ops: advisory, claim history, aliases and policy', () => {
    expect(rows('ops-demo', /exposed/).map((r) => r.service.split('/').pop())).toEqual([
      'billing',
      'checkout',
      'payments',
      'webhooks',
    ]);
    const claims = rows('ops-demo', /claimed/);
    expect(claims.map((r) => [r.region, !!r.invalidated])).toEqual([
      ['us-east-1', true],
      ['eu-central-1', false],
    ]);
    expect(rows('ops-demo', /monitoring/).map((r) => r.service)).toEqual(['Billing', 'Checkout']);
    expect(rows('ops-demo', /Regulated/)).toMatchObject([{ approved: 'true' }]);
  });

  it('docqa: the public reading leaves the internal cause out', () => {
    expect(rows('docqa-demo', /Every claim/)).toHaveLength(4);
    const open = rows('docqa-demo', /public/);
    expect(open).toHaveLength(2);
    expect(JSON.stringify(open)).not.toContain('replica');
  });

  it('bio: the inferred parent is not stated, and two classes lack a label', () => {
    const stated = rows('bio-demo', /hierarchy/).filter((r) => r.class.endsWith('Myocarditis'));
    expect(stated.map((r) => r.parent)).toEqual(['https://bio.example/Disorder']);
    expect(rows('bio-demo', /cardiac disorder/)).toHaveLength(1);
    expect(rows('bio-demo', /without a label/).map((r) => r.class)).toEqual([
      'https://bio.example/Cell',
      'https://bio.example/Organ',
    ]);
  });

  it('geo: every feeder has a length', () => {
    expect(rows('geo-demo', /lengths/).map((r) => Number(r.km))).toEqual([19.4, 11.8, 5.1, 4.2]);
  });
});

const who = (o: Partial<Whoami>): Whoami => ({
  authEnabled: true,
  principal: { kind: 'user', name: 'kim' },
  method: 'session',
  server: [],
  datasets: {},
  canMintTokens: false,
  logout: true,
  ...o,
});

describe('demoAccess', () => {
  const datasets = ['a', 'b'];

  it('lets a local caller and a server administrator create and write', () => {
    const all = { reason: null, create: true, writable: datasets };
    expect(demoAccess({ who: who({ authEnabled: false }), readOnly: false, datasets })).toEqual(
      all,
    );
    expect(
      demoAccess({ who: who({ server: ['server-admin'] }), readOnly: false, datasets }),
    ).toEqual(all);
  });

  it('limits a writer to the datasets it may write all of', () => {
    const levels = { a: 'write', b: 'read' } as const;
    expect(demoAccess({ who: who({ datasets: levels }), readOnly: false, datasets })).toEqual({
      reason: null,
      create: false,
      writable: ['a'],
    });
    const restricted = { a: { graphs: true } };
    expect(
      demoAccess({ who: who({ datasets: levels, restricted }), readOnly: false, datasets }).reason,
    ).toMatch(/has neither/);
  });

  it.each([
    ['a reader', { who: who({ datasets: { a: 'read' } }) }, /has neither/],
    ['a visitor', { who: who({ principal: { kind: 'anonymous' } }) }, /Sign in/],
    ['an unknown caller', { who: null }, /Checking/],
    ['a failed check', { who: who({ authEnabled: false }), error: 'no reply' }, /no reply/],
    ['a read-only server', { who: who({ authEnabled: false }), readOnly: true }, /read-only/],
    ['an unread mode', { who: who({ authEnabled: false }), readOnly: null }, /Checking whether/],
    [
      'a failed read of the mode',
      { who: who({ authEnabled: false }), readOnly: null, serverError: 'no reply' },
      /Could not check.*no reply/,
    ],
  ])('tells %s why nothing can be loaded', (_, o, reason) => {
    const access = demoAccess({ readOnly: false, ...o, datasets });
    expect(access.reason).toMatch(reason);
    expect(access).toMatchObject({ create: false, writable: [] });
    expect(!!access.retry).toBe('serverError' in o);
  });
});

it('names datasets', () => {
  expect(freeDatasetName('ops-demo', [])).toBe('ops-demo');
  expect(freeDatasetName('ops-demo', ['ops-demo', 'ops-demo-2'])).toBe('ops-demo-3');
  expect(validDatasetName('')).toBe(false);
  expect(validDatasetName('a/b')).toBe(false);
  expect(validDatasetName('a'.repeat(65))).toBe(false);
  // reserved for this console, and hidden files on disk
  expect(validDatasetName('ui')).toBe(false);
  expect(validDatasetName('.demo')).toBe(false);
  for (const ok of ['a', 'a'.repeat(64), 'ui2', 'a.b', '-a', '_a'])
    expect(validDatasetName(ok), ok).toBe(true);
});

describe('loadDemo', () => {
  const ID = '10775a7d-85cf-408f-8f90-d43a40837ccf';
  const ops = demoPreset('ops-demo')!;
  const docqa = demoPreset('docqa-demo')!;
  const revision = { datasetId: ID, branchId: ID, head: 4, supported: true };
  const fresh: DemoTarget = { kind: 'new', name: 'demo', type: 'mem' };
  const append: DemoTarget = { kind: 'existing', name: 'demo', mode: 'append', revision };
  const fetch = vi.fn<(url: string, init?: RequestInit) => Promise<Response>>();
  const controller = () => new AbortController();

  const OTHER = 'b8c1f1c2-3f0e-4b8e-9d55-0f4e6f3f7a10';
  const made = (o: object = {}) =>
    Response.json({ name: 'demo', id: ID, head: 0, quads: 0, ...o }, { status: 201 });
  const branches = (head: number, supported = true, id = ID) =>
    Response.json({
      dataset: 'demo',
      datasetId: id,
      ...(supported ? { uploadBranchIfMatch: true } : {}),
      branches: [{ name: 'main', id, head }],
    });
  const written = (head: number, o: object = {}) =>
    Response.json(
      {
        count: 71,
        dataset: 'demo',
        datasetId: ID,
        committed: true,
        commit: { seq: head + 1, parent: head, inserted: 71, deleted: 0 },
        ...o,
      },
      { headers: { 'Sparkles-Dataset-Id': ID, 'Sparkles-Commit': String(head + 1) } },
    );
  const refused = (status: number, error = 'refused') =>
    Response.json({ error }, { status, headers: { 'X-Request-Id': 'r-1' } });
  const calls = () => fetch.mock.calls.map(([url, init]) => `${init?.method ?? 'GET'} ${url}`);

  beforeEach(() => {
    fetch.mockReset();
    vi.stubGlobal('fetch', fetch);
  });
  afterEach(() => vi.unstubAllGlobals());

  it('creates, reads the head and writes on that head', async () => {
    fetch
      .mockResolvedValueOnce(made())
      .mockResolvedValueOnce(branches(0))
      .mockResolvedValueOnce(written(0));
    const steps: DemoStep[] = [];
    const out = await loadDemo(ops, fresh, controller().signal, (s) => steps.push(s));
    expect(out).toEqual({
      kind: 'loaded',
      dataset: 'demo',
      created: true,
      replaced: false,
      changed: true,
      commit: 1,
      inserted: 71,
    });
    expect(steps).toEqual(['create', 'check', 'write']);
    expect(calls()).toEqual([
      'POST /api/v1/datasets',
      'GET /api/v1/datasets/demo/branches',
      'POST /demo/upload?receipt=true',
    ]);
    expect(JSON.parse(String(fetch.mock.calls[0][1]?.body))).toEqual({
      dbName: 'demo',
      dbType: 'mem',
    });
    const { headers, body } = fetch.mock.calls[2][1]!;
    expect((headers as Headers).get('If-Match')).toBe(`W/"${ID}:0:ttl"`);
    const sent = (body as FormData).get('file') as File;
    expect(sent.name).toBe('ops-demo.trig');
    expect(await sent.text()).toBe(ops.payload);
  });

  it('asks for the text index, and does without it on a server that has none', async () => {
    fetch
      .mockResolvedValueOnce(refused(501))
      .mockResolvedValueOnce(made())
      .mockResolvedValueOnce(branches(0))
      .mockResolvedValueOnce(written(0));
    const out = await loadDemo(docqa, fresh, controller().signal);
    expect(out.kind).toBe('loaded');
    const bodies = fetch.mock.calls.slice(0, 2).map(([, i]) => JSON.parse(String(i?.body)));
    expect(bodies[0].text).toEqual({ predicates: ['urn:x-sparkles:quote'] });
    expect(bodies[1]).not.toHaveProperty('text');
  });

  it('adds to an existing dataset at the head that was shown', async () => {
    fetch.mockResolvedValueOnce(written(4));
    const out = await loadDemo(ops, append, controller().signal);
    expect(out).toMatchObject({ kind: 'loaded', created: false, replaced: false, commit: 5 });
    expect(calls()).toEqual(['POST /demo/upload?receipt=true']);
  });

  it('replaces every graph with one PUT of the document', async () => {
    fetch.mockResolvedValueOnce(written(4));
    const out = await loadDemo(ops, { ...append, mode: 'replace' }, controller().signal);
    expect(out).toMatchObject({ kind: 'loaded', replaced: true });
    expect(calls()).toEqual(['PUT /demo/data?receipt=true']);
    const init = fetch.mock.calls[0][1]!;
    expect((init.headers as Headers).get('If-Match')).toBe(`W/"${ID}:4:ttl"`);
    expect(init.redirect).toBe('error');
    expect((init.body as File).type).toBe('application/trig');
  });

  it('reports a load that changed nothing', async () => {
    fetch.mockResolvedValueOnce(
      Response.json(
        { count: 0, dataset: 'demo', datasetId: ID, committed: false, commit: { seq: 4 } },
        { headers: { 'Sparkles-Dataset-Id': ID, 'Sparkles-Commit': '4' } },
      ),
    );
    expect(await loadDemo(ops, append, controller().signal)).toMatchObject({
      kind: 'loaded',
      changed: false,
      inserted: 0,
    });
  });

  it.each([
    [409, false],
    [403, false],
    [503, true],
  ])('a create answered %i is unknown: %s, and sends no data', async (status, unknown) => {
    fetch.mockResolvedValueOnce(refused(status));
    const out = await loadDemo(ops, fresh, controller().signal);
    expect(out).toMatchObject({
      kind: 'failed',
      step: 'create',
      created: false,
      unknown,
      status,
      message: 'refused',
      requestId: 'r-1',
    });
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it('sends no data when the new dataset cannot be written conditionally', async () => {
    fetch.mockResolvedValueOnce(made()).mockResolvedValueOnce(branches(0, false));
    const out = await loadDemo(ops, fresh, controller().signal);
    expect(out).toMatchObject({ kind: 'failed', step: 'check', created: true, unknown: false });
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it.each([
    ['was deleted and created again', () => branches(0, true, OTHER), /Another dataset/],
    ['was written to', () => branches(1), /Something else wrote/],
  ])('sends no data when the new dataset %s', async (_, reply, message) => {
    fetch.mockResolvedValueOnce(made()).mockResolvedValueOnce(reply());
    const out = await loadDemo(ops, fresh, controller().signal);
    expect(out).toMatchObject({ kind: 'failed', step: 'check', created: true, unknown: false });
    expect((out as { message: string }).message).toMatch(message);
    expect(calls()).toEqual(['POST /api/v1/datasets', 'GET /api/v1/datasets/demo/branches']);
  });

  it.each([
    ['no id', { id: undefined }],
    ['another name', { name: 'other' }],
    ['a later head', { head: 1 }],
    ['no head', { head: undefined }],
    ['quads', { quads: 3 }],
  ])('sends no data when the creation response has %s', async (_, o) => {
    fetch
      .mockResolvedValueOnce(made(o))
      .mockResolvedValueOnce(branches((o as { head?: number }).head ?? 0));
    const out = await loadDemo(ops, fresh, controller().signal);
    expect(out).toMatchObject({ kind: 'failed', step: 'check', created: true, unknown: false });
    expect(calls()).not.toContain('POST /demo/upload?receipt=true');
  });

  describe('demoContents', () => {
    const read = (info: object, list = branches(4)) => {
      fetch.mockImplementation(async (url) =>
        url.endsWith('/branches')
          ? list
          : Response.json({ name: 'demo', id: ID, head: 4, quads: 2, ...info }),
      );
      return demoContents('demo');
    };

    it('takes the head and the count of one commit', async () => {
      expect(await read({})).toEqual({ revision, quads: 2 });
      expect(await read({ quads: 0 }, branches(4))).toMatchObject({ quads: 0 });
    });

    it.each([
      ['another dataset', { id: OTHER }, /changed while/],
      ['no id', { id: undefined }, /changed while/],
      ['another name', { name: 'other' }, /changed while/],
      ['another head', { head: 5 }, /changed while/],
      ['no head', { head: undefined }, /changed while/],
      ['no count', { quads: undefined }, /how many quads/],
      ['a negative count', { quads: -1 }, /how many quads/],
      ['a fractional count', { quads: 1.5 }, /how many quads/],
      ['a count that is text', { quads: '0' }, /how many quads/],
    ])('refuses %s', async (_, info, message) => {
      await expect(read(info)).rejects.toThrow(message);
    });
  });

  it.each([
    ['a moved head', () => refused(412), false],
    ['a validation refusal', () => refused(422), false],
    ['a server error', () => refused(500), true],
    ['a receipt of another commit', () => written(9), true],
    ['a reply without a receipt', () => Response.json({ count: 71 }), true],
  ])('never takes %s for a success', async (_, reply, unknown) => {
    fetch.mockResolvedValueOnce(reply());
    const out = await loadDemo(ops, append, controller().signal);
    expect(out).toMatchObject({ kind: 'failed', step: 'write', unknown });
  });

  it('a lost connection leaves the outcome unknown', async () => {
    fetch.mockRejectedValueOnce(new TypeError('Failed to fetch'));
    const out = await loadDemo(ops, append, controller().signal);
    expect(out).toMatchObject({ kind: 'failed', step: 'write', unknown: true, status: 0 });
  });

  it('stops between requests without sending the next one', async () => {
    const c = controller();
    fetch.mockResolvedValueOnce(made()).mockImplementationOnce(async () => {
      c.abort();
      return branches(0);
    });
    const out = await loadDemo(ops, fresh, c.signal);
    expect(out).toMatchObject({ kind: 'stopped', step: 'check', created: true, unknown: false });
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it('a write that was stopped may still have happened', async () => {
    const c = controller();
    fetch.mockImplementationOnce(
      (_, init) =>
        new Promise((_, reject) => {
          init!.signal!.addEventListener('abort', () => reject(init!.signal!.reason));
          c.abort();
        }),
    );
    const out = await loadDemo(ops, append, c.signal);
    expect(out).toMatchObject({ kind: 'stopped', step: 'write', unknown: true });
  });
});

describe('demoProblem', () => {
  const base = {
    kind: 'failed',
    created: false,
    unknown: false,
    status: 400,
    message: '',
  } as const;

  it('says what is known and what to do', () => {
    const say = (o: object) => {
      const { title, next } = demoProblem({ ...base, step: 'write', ...o }, 'demo');
      return `${title} ${next}`.trim();
    };
    expect(say({ step: 'create' })).toBe('Could not create demo.');
    expect(say({ step: 'create', status: 409 })).toMatch(/another name/);
    expect(say({ step: 'create', unknown: true })).toMatch(/not known whether demo was created/);
    expect(say({})).toBe('No data was loaded into demo.');
    expect(say({ status: 412 })).toMatch(/changed after/);
    expect(say({ step: 'check', created: true })).toMatch(/^No data.*demo was created\.$/);
    // nothing of a new dataset was shown, and it may not be the listed one any more
    expect(say({ status: 412, created: true })).toMatch(/changed before the data was loaded/);
    expect(say({ unknown: true })).toMatch(/not known whether the data was loaded.*quad count/);
  });
});

it('uses operations that the server documents', () => {
  const spec = JSON.parse(
    readFileSync(new URL('../../../docs/openapi.json', import.meta.url), 'utf8'),
  );
  const op = (path: string, method: string) => {
    const o = spec.paths[path]?.[method];
    expect(o, `${method} ${path}`).toBeDefined();
    return o;
  };
  const headers = (o: { parameters: { $ref?: string }[] }) => o.parameters.map((p) => p.$ref);
  expect(op('/api/v1/datasets', 'post')['x-sparkles-permission']).toBe('server-admin');
  expect(op('/api/v1/datasets/{ds}/branches', 'get')).toBeDefined();
  for (const o of [op('/{ds}/upload', 'post'), op('/{ds}/data', 'put')]) {
    expect(headers(o)).toContain('#/components/parameters/ifMatch');
    expect(headers(o)).toContain('#/components/parameters/receipt');
    expect(o['x-sparkles-permission']).toBe('write');
  }
  const formats = Object.keys(spec.components.requestBodies.RdfData.content);
  for (const p of DEMO_PRESETS) expect(formats).toContain(p.mediaType);
});
