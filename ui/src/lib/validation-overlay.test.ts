import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ShaclResult } from './api';
import {
  badges,
  componentKind,
  confirmedReceipt,
  applyUpdate,
  branchRevision,
  previewUpdate,
  countsText,
  fixGraph,
  sourceFixGraph,
  focusable,
  fromShacl,
  fromShex,
  groupResults,
  literalNodeId,
  nodesOf,
  overlayTraceGuidance,
  probeGuard,
  resolution,
  resultsByNode,
  validateNodes,
  type VResult,
  type WritePreview,
} from './validation-overlay';

const EX = 'http://example.org/';
const SH = 'http://www.w3.org/ns/shacl#';
const uri = (v: string) => ({ type: 'uri' as const, value: v });
const lit = (v: string) => ({ type: 'literal' as const, value: v });

const r = (over: Partial<ShaclResult> = {}): VResult =>
  fromShacl({
    focusNode: uri(EX + 'p17'),
    resultPath: uri(EX + 'email'),
    value: lit('a@x'),
    sourceShape: uri(EX + 'PersonShape'),
    sourceConstraintComponent: uri(SH + 'PatternConstraintComponent'),
    severity: uri(SH + 'Violation'),
    messages: ['not an email address'],
    ...over,
  });

afterEach(() => vi.unstubAllGlobals());

describe('results', () => {
  it('normalizes SHACL and ShEx results', () => {
    expect(componentKind(SH + 'MinCountConstraintComponent')).toBe('minCount');
    const x = r();
    expect(x).toMatchObject({ kind: 'pattern', path: EX + 'email', severity: 'violation' });
    expect(r({ severity: uri(SH + 'Warning') }).severity).toBe('warning');
    const s = fromShex({
      node: uri(EX + 'p1'),
      shape: { type: 'start' },
      status: 'nonconformant',
      reason: 'why',
      appinfo: {
        failures: [
          { kind: 'cardinality', predicate: EX + 'name', inverse: false, min: 1, max: 1, count: 0 },
          { kind: 'datatype', value: lit('x'), constraint: 'xsd:integer' },
        ],
      },
    });
    expect(s.map((v) => v.kind)).toEqual(['cardinality', 'datatype']);
    expect(s[0]).toMatchObject({ shape: 'START', path: EX + 'name', min: 1, count: 0 });
    expect(fromShex({ node: uri(EX + 'p1'), shape: uri(EX + 'S'), status: 'conformant' })).toEqual(
      [],
    );
  });

  it('maps results to the drawn focus node and the literal drawn as a value', () => {
    const lid = literalNodeId(uri(EX + 'p17'), EX + 'email', lit('a@x'));
    const drawn = new Set([`<${EX}p17>`, lid]);
    expect(nodesOf(r(), drawn)).toEqual([`<${EX}p17>`, lid]);
    // a path of more than one predicate: any literal of the focus with the value
    expect(nodesOf(r({ resultPath: { type: 'path', value: 'x/y' } }), drawn)).toEqual([
      `<${EX}p17>`,
      lid,
    ]);
    // not drawn
    expect(nodesOf(r({ focusNode: uri(EX + 'other') }), drawn)).toEqual([]);
  });

  it('badges carry the count and the worst severity', () => {
    const drawn = new Set([`<${EX}p17>`, `<${EX}p18>`]);
    const rs = [
      r({ severity: uri(SH + 'Warning'), value: null }),
      r({ value: null }),
      r({ focusNode: uri(EX + 'p18'), severity: uri(SH + 'Info'), value: null }),
    ];
    const b = badges(resultsByNode(rs, drawn));
    expect(b.get(`<${EX}p17>`)).toEqual({
      count: 2,
      worst: 'violation',
      text: '✕2',
      words: '1 violation, 1 warning',
    });
    expect(b.get(`<${EX}p18>`)?.text).toBe('ⓘ1');
    expect(countsText([r(), r()])).toBe('2 violations');
    expect(groupResults(rs).length).toBe(1);
    expect(groupResults([...rs, r({ sourceShape: uri(EX + 'Other') })]).length).toBe(2);
  });

  it('validates IRIs and blank nodes only, once each', () => {
    expect(focusable([uri('a'), lit('x'), uri('a'), { type: 'bnode', value: 'b1' }])).toEqual([
      uri('a'),
      { type: 'bnode', value: 'b1' },
    ]);
  });

  it('computes unified SHACL and ShEx overlay trace guidance without mislabeling positive under-min counts', () => {
    // SHACL absent-value constraints delegate to shaclTraceAbsence
    expect(
      overlayTraceGuidance(
        r({ value: null, sourceConstraintComponent: uri(SH + 'MinCountConstraintComponent') }),
      ),
    ).toEqual({ summary: 'no value', value: null, missingValue: true });
    expect(
      overlayTraceGuidance(
        r({
          value: null,
          sourceConstraintComponent: uri(SH + 'QualifiedMinCountConstraintComponent'),
        }),
      ),
    ).toEqual({ summary: 'missing value', value: null, missingValue: true });
    expect(
      overlayTraceGuidance(
        r({ value: null, sourceConstraintComponent: uri(SH + 'HasValueConstraintComponent') }),
      ),
    ).toEqual({ summary: 'missing value', value: null, missingValue: true });
    expect(
      overlayTraceGuidance(
        r({ value: null, sourceConstraintComponent: uri(SH + 'MaxCountConstraintComponent') }),
      ),
    ).toEqual({ summary: '(too many)', value: '(too many)', missingValue: false });
    expect(
      overlayTraceGuidance(
        r({
          value: null,
          sourceConstraintComponent: uri(SH + 'QualifiedMaxCountConstraintComponent'),
        }),
      ),
    ).toEqual({ summary: '(too many)', value: '(too many)', missingValue: false });
    expect(
      overlayTraceGuidance(
        r({ value: null, sourceConstraintComponent: uri(SH + 'DatatypeConstraintComponent') }),
      ),
    ).toEqual({ summary: null, value: null, missingValue: false });
    // Present value passes through untouched
    const withValue = r();
    expect(overlayTraceGuidance(withValue)).toEqual({
      summary: null,
      value: withValue.value,
      missingValue: false,
    });

    // ShEx cardinality: zero count vs positive count below min vs over max
    const [zeroMin, posUnderMin, overMax] = fromShex({
      node: uri(EX + 'p1'),
      shape: uri(EX + 'PersonShape'),
      status: 'nonconformant',
      appinfo: {
        failures: [
          { kind: 'cardinality', predicate: EX + 'name', inverse: false, min: 1, max: 1, count: 0 },
          { kind: 'cardinality', predicate: EX + 'tag', inverse: false, min: 2, max: 5, count: 1 },
          { kind: 'cardinality', predicate: EX + 'role', inverse: false, min: 0, max: 1, count: 3 },
        ],
      },
    });
    expect(overlayTraceGuidance(zeroMin)).toEqual({
      summary: 'no value',
      value: null,
      missingValue: true,
    });
    expect(overlayTraceGuidance(posUnderMin)).toEqual({
      summary: '(too few: 1/2)',
      value: '(too few: 1/2)',
      missingValue: false,
    });
    expect(overlayTraceGuidance(overMax)).toEqual({
      summary: '(too many: 3/1)',
      value: '(too many: 3/1)',
      missingValue: false,
    });
  });
});

describe('resolution', () => {
  const preview = (results: Record<string, unknown>[], truncated = false): WritePreview => ({
    dryRun: true,
    wouldCommit: true,
    outcome: 'commit',
    head: 3,
    validation: { language: 'shacl', status: 'warned', strategy: 'full', results, truncated },
  });
  it('resolves one focused result when a different constraint still rejects the candidate', () => {
    const p = preview([], true);
    p.validation!.status = 'rejected';
    p.validation!.focused = {
      nodes: [r().focus],
      conforms: false,
      results: [
        {
          focusNode: r().focus,
          resultPath: null,
          value: null,
          sourceShape: uri(EX + 'Other'),
          sourceConstraintComponent: uri(SH + 'MinCountConstraintComponent'),
          severity: uri(SH + 'Violation'),
          messages: ['Missing name'],
        },
      ],
    };
    expect(resolution(r(), p)).toBe('resolved');
  });
  it('uses complete evidence for the selected focus even when the summary is truncated', () => {
    const p = preview([], true);
    const focused = { nodes: [r().focus], conforms: true, results: [] };
    p.validation!.focused = focused;
    expect(resolution(r(), p)).toBe('resolved');
    focused.nodes = [uri(EX + 'other')];
    expect(resolution(r(), p)).toBe('unknown');
    focused.nodes = [r().focus];
    focused.conforms = false;
    expect(resolution(r(), p)).toBe('unknown');
  });
  it('reads the guard summary of a preview', () => {
    const x = r();
    const same = {
      focusNode: uri(EX + 'p17'),
      sourceShape: uri(EX + 'PersonShape'),
      sourceConstraintComponent: uri(SH + 'PatternConstraintComponent'),
      resultPath: uri(EX + 'email'),
      value: lit('a@x'),
    };
    expect(resolution(x, preview([same]))).toBe('remains');
    expect(resolution(x, preview([]))).toBe('resolved');
    expect(resolution(x, preview([], true))).toBe('unknown');
    expect(resolution(x, { ...preview([]), validation: undefined })).toBe('unknown');
  });
});

const datasetId = 'fde22d87-a05d-43d6-9fb4-d6f356bb9642';
const draft = { datasetId, branchId: 'a67af52f-6a13-4a84-8def-981b97bfed95', commit: 3 };
const mainHeaders = { 'Sparkles-Dataset-Id': datasetId, 'Sparkles-Commit': '3' };
const draftHeaders = {
  ...mainHeaders,
  'Sparkles-Branch': 'draft',
  'Sparkles-Branch-Id': draft.branchId,
};

describe('validation target identity', () => {
  it('accepts a no-op on a draft even when the unchanged commit originated on main', async () => {
    const body = { dataset: 'ds', datasetId, committed: false, commit: { seq: 3, branch: 'main' } };
    const response = Response.json(body, { headers: draftHeaders });
    expect(await confirmedReceipt('ds@draft', draft, response)).toEqual(body);
  });

  it.each(['Sparkles-Branch-Id', 'Sparkles-Dataset-Id', 'Sparkles-Commit'])(
    'refuses a receipt missing %s',
    async (key) => {
      const headers = new Headers(draftHeaders);
      headers.delete(key);
      const response = Response.json(
        { dataset: 'ds', datasetId, committed: false, commit: { seq: 3 } },
        { headers },
      );
      await expect(confirmedReceipt('ds@draft', draft, response)).rejects.toThrow(/Refresh/);
    },
  );

  it('rejects inconsistent commit numbers in a main receipt', async () => {
    const response = Response.json(
      { dataset: 'ds', datasetId, committed: true, commit: { seq: 4 } },
      { headers: mainHeaders },
    );
    await expect(
      confirmedReceipt('ds', { ...draft, branchId: datasetId }, response),
    ).rejects.toThrow(/Refresh/);
  });

  it.each([200, 422])('checks the UUID on a %i preview', async (status) => {
    const body = {
      dataset: 'ds',
      datasetId,
      head: 3,
      dryRun: true,
      outcome: status === 200 ? 'commit' : 'rejected',
      wouldCommit: true,
      committed: false,
      commit: { seq: 4, parent: 3, inserted: 1, deleted: 0 },
      changes: {
        total: 1,
        limit: 20,
        truncated: false,
        quads: [{ op: '+', subject: '<urn:s>', predicate: '<urn:p>', object: '"x"', graph: null }],
      },
      ...(status === 422 ? { error: 'guard' } : {}),
    };
    const marked = {
      ...draftHeaders,
      'Sparkles-Dry-Run': 'true',
      'Sparkles-Dry-Run-Outcome': body.outcome,
    };
    const headers = {
      ...marked,
      'Sparkles-Branch-Id': 'dc80c78b-063c-43b3-9d40-180a51116ae9',
    };
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValueOnce(Response.json(body, { headers, status }))
        .mockResolvedValueOnce(Response.json(body, { headers: marked, status })),
    );
    await expect(previewUpdate('ds@draft', 'INSERT DATA {}', draft)).rejects.toThrow(/Refresh/);
    await expect(previewUpdate('ds@draft', 'INSERT DATA {}', draft)).resolves.toEqual({
      report: body,
      canApply: false,
    });
  });

  it('refuses a focused report from a different branch even without a progress listener', async () => {
    vi.stubGlobal('fetch', async () => Response.json({ results: [] }, { headers: mainHeaders }));
    await expect(
      validateNodes('ds@draft', { kind: 'guard' }, 'shacl', [uri(EX + 'p1')]),
    ).rejects.toThrow(/draft/);
  });
});

describe('requests', () => {
  it('sends batches of focus nodes, one at a time, to the stored shapes', async () => {
    const calls: { url: string; body: string }[] = [];
    let inFlight = 0;
    let most = 0;
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string, init: RequestInit) => {
        inFlight++;
        most = Math.max(most, inFlight);
        calls.push({ url, body: String(init.body) });
        await new Promise((res) => setTimeout(res, 1));
        inFlight--;
        return new Response(JSON.stringify({ conforms: true, results: [] }), {
          headers: { ...mainHeaders, 'Content-Type': 'application/json' },
        });
      }),
    );
    const nodes = Array.from({ length: 1200 }, (_, i) => uri(`${EX}n${i}`));
    await validateNodes('ds', { kind: 'guard' }, 'shacl', nodes, { at: 'commit:3' });
    expect(calls.length).toBe(3);
    expect(most).toBe(1);
    expect(calls[0].url).toContain('/ds/shacl?at=commit%3A3&shapes=guard');
    expect(new URLSearchParams(calls[0].body).getAll('target').length).toBe(500);
    expect(new URLSearchParams(calls[2].body).getAll('target').length).toBe(200);
  });

  it('asks a ShEx guard with START for every node', async () => {
    let body = '';
    let url = '';
    vi.stubGlobal(
      'fetch',
      vi.fn(async (u: string, init: RequestInit) => {
        if (u.includes('/results')) return new Response('{}', { status: 404 });
        url = u;
        body = String(init.body);
        return new Response(
          JSON.stringify({ conforms: false, counts: {}, results: [], warnings: [], millis: 0 }),
          { headers: mainHeaders },
        );
      }),
    );
    await validateNodes('ds', { kind: 'guard' }, 'shex', [
      uri(EX + 'a'),
      { type: 'bnode', value: 'b1' },
    ]);
    expect(url).toContain('/api/v1/datasets/ds/validation/shex?schema=guard&results=nonconformant');
    expect(new URLSearchParams(body).get('map')).toBe(`<${EX}a>@START,_:b1@START`);
  });

  it('reads the results at the head from the quality record', async () => {
    const calls: string[] = [];
    let form = new URLSearchParams();
    const result = {
      focusNode: uri(EX + 'n0'),
      resultPath: uri(EX + 'name'),
      sourceShape: uri(EX + 'S'),
      sourceConstraintComponent: uri('http://www.w3.org/ns/shacl#MinCountConstraintComponent'),
      severity: uri('http://www.w3.org/ns/shacl#Warning'),
      messages: ['one name'],
    };
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string, init: RequestInit) => {
        calls.push(url);
        form = new URLSearchParams(String(init.body));
        return Response.json(
          { total: 1, results: [{ key: 'k', count: 1, introducedIn: 4, result }] },
          { headers: mainHeaders },
        );
      }),
    );
    const nodes = Array.from({ length: 501 }, (_, i) => uri(`${EX}n${i}`));
    const { results } = await validateNodes('ds', { kind: 'guard' }, 'shacl', nodes);
    expect(calls).toEqual([
      '/api/v1/datasets/ds/validation/results',
      '/api/v1/datasets/ds/validation/results',
    ]);
    expect(form.getAll('focus')).toEqual([`<${EX}n500>`]);
    expect(results).toHaveLength(2);
    expect(results[0]).toMatchObject({ kind: 'minCount', path: EX + 'name', severity: 'warning' });
  });

  it('validates when the record keeps one of several results that can differ', async () => {
    const shape = { type: 'bnode', value: 'b0' };
    const result = (severity: string) => ({
      focusNode: uri(EX + 'n'),
      sourceShape: shape,
      sourceConstraintComponent: uri('http://www.w3.org/ns/shacl#MinCountConstraintComponent'),
      severity: uri(`http://www.w3.org/ns/shacl#${severity}`),
      messages: [severity],
    });
    let calls: string[] = [];
    let kept: object = { count: 2 };
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string) => {
        calls.push(url.split('?')[0]);
        return Response.json(
          url.includes('/results')
            ? {
                total: 1,
                results: [{ key: 'k', introducedIn: 4, result: result('Warning'), ...kept }],
              }
            : { conforms: false, results: [result('Warning'), result('Violation')] },
          { headers: mainHeaders },
        );
      }),
    );
    const { results } = await validateNodes('ds', { kind: 'guard' }, 'shacl', [uri(EX + 'n')]);
    expect(calls).toEqual(['/api/v1/datasets/ds/validation/results', '/ds/shacl']);
    expect(results.map((r) => r.severity)).toEqual(['warning', 'violation']);
    // one is left, and the record does not know which
    calls = [];
    kept = { count: 1, stale: true };
    await validateNodes('ds', { kind: 'guard' }, 'shacl', [uri(EX + 'n')]);
    expect(calls).toEqual(['/api/v1/datasets/ds/validation/results', '/ds/shacl']);
    calls = [];
    kept = { count: 1 };
    await validateNodes('ds', { kind: 'guard' }, 'shacl', [uri(EX + 'n')]);
    expect(calls).toEqual(['/api/v1/datasets/ds/validation/results']);
  });

  it('validates when the record lacks the head, has more results, or is not the guard', async () => {
    let calls: string[] = [];
    let answer: () => Response = () => Response.json({}, { status: 404 });
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string) => {
        calls.push(url.split('?')[0]);
        return url.includes('/results')
          ? answer()
          : Response.json({ conforms: true, results: [] }, { headers: mainHeaders });
      }),
    );
    const record = '/api/v1/datasets/ds/validation/results';
    const nodes = Array.from({ length: 501 }, (_, i) => uri(`${EX}n${i}`));
    await validateNodes('ds', { kind: 'guard' }, 'shacl', nodes);
    expect(calls).toEqual([record, '/ds/shacl', '/ds/shacl']);
    calls = [];
    answer = () => Response.json({ total: 9, results: [] }, { headers: mainHeaders });
    await validateNodes('ds', { kind: 'guard' }, 'shacl', nodes.slice(0, 1));
    expect(calls).toEqual([record, '/ds/shacl']);
    calls = [];
    await validateNodes('ds', { kind: 'guard' }, 'shacl', nodes.slice(0, 1), { at: 'commit:3' });
    await validateNodes('ds', { kind: 'graph', iri: EX + 'g' }, 'shacl', nodes.slice(0, 1));
    expect(calls).toEqual(['/ds/shacl', '/ds/shacl']);
    answer = () => Response.json({ error: 'no' }, { status: 403 });
    await expect(
      validateNodes('ds', { kind: 'guard' }, 'shacl', nodes.slice(0, 1)),
    ).rejects.toThrow(/no/);
  });

  it('probes the guard', async () => {
    const answer = (status: number, error: string) =>
      vi.stubGlobal(
        'fetch',
        vi.fn(async () => new Response(JSON.stringify({ error }), { status })),
      );
    answer(404, '/ds has no write-time validation');
    expect(await probeGuard('ds')).toEqual({ state: 'none' });
    answer(400, 'the write-time guard of /ds validates ShEx: use /ds/shex?schema=guard');
    expect(await probeGuard('ds')).toEqual({ state: 'shex' });
    answer(403, 'your access is limited to some graphs');
    expect(await probeGuard('ds')).toEqual({
      state: 'restricted',
      message: 'Validation needs access to every graph',
    });
  });
});

describe('review round 1: resolution needs coverage and the value', () => {
  const same = {
    focusNode: uri(EX + 'p17'),
    sourceShape: uri(EX + 'PersonShape'),
    sourceConstraintComponent: uri(SH + 'PatternConstraintComponent'),
    resultPath: uri(EX + 'email'),
  };
  const p = (over: Partial<WritePreview>, v: Record<string, unknown> = {}): WritePreview => ({
    dryRun: true,
    wouldCommit: true,
    outcome: 'commit',
    head: 3,
    changes: { total: 1, limit: 20, truncated: false, quads: [] },
    ...over,
    validation: { language: 'shacl', status: 'warned', results: [], truncated: false, ...v },
  });
  const quad = (subject: string) => ({
    op: '+' as const,
    subject,
    predicate: `<${EX}other>`,
    object: '"x"',
    graph: null,
  });
  it('an incremental summary that did not validate the focus node is not conclusive', () => {
    const x = r();
    const other = p(
      { changes: { total: 1, limit: 20, truncated: false, quads: [quad(`<${EX}q>`)] } },
      { strategy: 'incremental' },
    );
    expect(resolution(x, other)).toBe('unknown');
    const touched = p(
      { changes: { total: 1, limit: 20, truncated: false, quads: [quad(`<${EX}p17>`)] } },
      { strategy: 'incremental', total: 0 },
    );
    expect(resolution(x, touched)).toBe('resolved');
    expect(resolution(x, p({}, { strategy: 'full', status: 'skipped' }))).toBe('unknown');
    expect(resolution(x, p({}, { strategy: 'full' }))).toBe('resolved');
  });
  it('another value of the same constraint is another result', () => {
    const x = r({ value: lit('blue') });
    const other = { ...same, value: lit('pink') };
    expect(resolution(x, p({}, { strategy: 'full', results: [other] }))).toBe('resolved');
    expect(
      resolution(x, p({}, { strategy: 'full', results: [{ ...same, value: lit('blue') }] })),
    ).toBe('remains');
  });
});

describe('review round 1: the graph of the guard', () => {
  it('maps the dataGraph of the configuration', () => {
    expect(fixGraph(undefined)).toBeNull();
    expect(fixGraph('default')).toBeNull();
    expect(fixGraph(['urn:x-arq:DefaultGraph'])).toBeNull();
    expect(fixGraph(['http://g/1'])).toBe('http://g/1');
    expect(fixGraph('union')).toBe('choose');
    expect(fixGraph(['http://g/1', 'http://g/2'])).toBe('choose');
  });
});

describe('review round 2: coverage of the selected shape and the union default graph', () => {
  const p = (v: Record<string, unknown>, quads: string[] = []): WritePreview => ({
    dryRun: true,
    wouldCommit: true,
    outcome: 'commit',
    head: 3,
    changes: {
      total: quads.length,
      limit: 20,
      truncated: false,
      quads: quads.map((subject) => ({
        op: '+' as const,
        subject,
        predicate: `<${EX}name>`,
        object: '"Ana"',
        graph: null,
      })),
    },
    validation: { language: 'shacl', status: 'warned', truncated: false, results: [], ...v },
  });
  it('an incremental summary is conclusive only when it lists every result of the state', () => {
    const x = r();
    // another shape on the same node: the name shape was validated, the email result stays
    expect(resolution(x, p({ strategy: 'incremental', total: 1 }, [`<${EX}p17>`]))).toBe('unknown');
    expect(resolution(x, p({ strategy: 'incremental', total: 0 }, [`<${EX}p17>`]))).toBe(
      'resolved',
    );
    expect(resolution(x, p({ strategy: 'incremental' }, [`<${EX}p17>`]))).toBe('unknown');
  });
  it('a guard over the default graph of a union-default server needs a graph', () => {
    expect(fixGraph(undefined, true)).toBe('choose');
    expect(fixGraph('default', true)).toBe('choose');
    expect(fixGraph(['urn:x-arq:DefaultGraph'], true)).toBe('choose');
    expect(fixGraph(['http://g/1'], true)).toBe('http://g/1');
    expect(fixGraph('default', false)).toBeNull();
  });
});

describe('merge review: the graph of a fix for each source', () => {
  it('the shapes-graph and editor sources name a graph on a union-default server', () => {
    expect(sourceFixGraph('guard', 'http://g/1', true)).toBe('http://g/1');
    expect(sourceFixGraph('graph', 'http://g/1', false)).toBeNull();
    expect(sourceFixGraph('graph', null, true)).toBe('choose');
    expect(sourceFixGraph('editor', null, true)).toBe('choose');
    expect(sourceFixGraph('editor', null, null)).toBe('choose');
  });
});

describe('reviewed validation writes', () => {
  const applyType = 'application/vnd.sparkles.update-apply+json';
  const headers = {
    ...draftHeaders,
    'Sparkles-Dry-Run': 'true',
    'Sparkles-Dry-Run-Outcome': 'commit',
    'Accept-Post': `application/sparql-update, ${applyType}`,
  };
  const quad = { op: '+', subject: '<urn:s>', predicate: '<urn:p>', object: '"a"', graph: null };
  const changes = { limit: 20, total: 1, truncated: false, quads: [quad] };
  const report = {
    dataset: 'ds',
    datasetId,
    head: 3,
    dryRun: true,
    committed: false,
    outcome: 'commit',
    wouldCommit: true,
    commit: { seq: 5, parent: 3, inserted: 1, deleted: 0 },
    changes,
  };
  const text = '  INSERT DATA { <urn:s> <urn:p> "a&update=DROP ALL" }\n';
  const preview = () => previewUpdate('ds@draft', text, draft);

  it('uses only inert envelopes and binds the exact text and serving tag', async () => {
    const send = vi.fn(async (_path: string, _init: RequestInit) =>
      Response.json(report, { headers }),
    );
    vi.stubGlobal('fetch', send);
    const result = await preview();
    expect(send.mock.calls[0][0]).toBe('/ds@draft/update?changes=20');
    expect(result).toEqual({ report, canApply: true });
    await applyUpdate('ds@draft', text, draft);
    expect(send.mock.calls[1][0]).toBe('/ds@draft/update?receipt=true');
    expect(send).toHaveBeenCalledTimes(2);
    for (const [i, [, init]] of send.mock.calls.entries()) {
      expect(init).toMatchObject({ method: 'POST', redirect: 'error' });
      const sent = new Headers(init.headers);
      expect(sent.get('Accept')).toBe('application/json');
      expect(sent.get('Content-Type')).toBe(
        i ? applyType : 'application/vnd.sparkles.update-preview+json',
      );
      expect(sent.get('If-Match')).toBe(i ? `W/"${draft.branchId}:3:ttl"` : null);
      expect(init.body).not.toContain('&');
      expect(JSON.parse(String(init.body))).toEqual(
        i ? { applyUpdate: text, datasetId } : { previewUpdate: text },
      );
    }
  });

  it('carries the reviewed graph through Apply and refuses a diff in another graph', async () => {
    const send = vi.fn(async (_path: string, _init: RequestInit) =>
      Response.json(report, { headers }),
    );
    vi.stubGlobal('fetch', send);
    const focus = uri('urn:s');
    await expect(
      previewUpdate('ds@draft', text, draft, 20, undefined, 'urn:g', focus),
    ).rejects.toThrow();
    await previewUpdate('ds@draft', text, draft, 20, undefined, 'default', focus);
    await applyUpdate('ds@draft', text, draft, 'default');
    expect(JSON.parse(String(send.mock.calls[1][1].body))).toEqual({
      previewUpdate: text,
      graph: 'default',
      focus: ['<urn:s>'],
    });
    expect(JSON.parse(String(send.mock.calls[2][1].body))).toEqual({
      applyUpdate: text,
      graph: 'default',
      datasetId,
    });
  });

  it('names the program of an inference comparison that lists no changes', async () => {
    const { changes: _, ...unlisted } = report;
    const send = vi.fn(async (_path: string) => Response.json(unlisted, { headers }));
    vi.stubGlobal('fetch', send);
    const read = (changes: number) =>
      previewUpdate(
        'ds@draft',
        text,
        draft,
        changes,
        undefined,
        undefined,
        undefined,
        true,
        'owl-rl',
      );
    await expect(read(0)).resolves.toMatchObject({ canApply: true });
    expect(send.mock.calls[0][0]).toBe(
      '/ds@draft/update?changes=0&entailments=true&profile=owl-rl',
    );
    await expect(read(20)).rejects.toThrow(/consistent/);
  });

  it.each([400, 415])('never falls back to a raw write on legacy HTTP %i', async (status) => {
    const send = vi.fn(async () =>
      Response.json({ error: "missing 'update' parameter" }, { status }),
    );
    vi.stubGlobal('fetch', send);
    await expect(preview()).rejects.toThrow(/does not support/);
    expect(send).toHaveBeenCalledTimes(1);
  });

  it('shows an inherited unchanged head without authorizing Apply', async () => {
    const noOp = {
      ...report,
      outcome: 'no-change',
      wouldCommit: false,
      commit: { ...report.commit, seq: 3, parent: 2 },
      changes: { ...changes, total: 0, quads: [] },
    };
    vi.stubGlobal('fetch', async () =>
      Response.json(noOp, {
        headers: { ...headers, 'Sparkles-Dry-Run-Outcome': 'no-change' },
      }),
    );
    expect(await preview()).toEqual({ report: noOp, canApply: false });
  });

  it('accepts the report of a caller whose grants cover only some graphs', async () => {
    const restricted = { ...report, commit: { seq: 4, parent: 3 } };
    vi.stubGlobal('fetch', async () => Response.json(restricted, { headers }));
    expect(await preview()).toMatchObject({ report: restricted });
  });

  it.each(['', '*/*', applyType + '-other'])(
    'does not infer Apply support from %j',
    async (accept) => {
      vi.stubGlobal('fetch', async () =>
        Response.json(
          { ...report, canApply: true },
          { headers: { ...headers, 'Accept-Post': accept } },
        ),
      );
      expect(await preview()).toMatchObject({ canApply: false, report });
    },
  );

  it.each([
    { committed: true },
    { wouldCommit: false },
    { head: 4 },
    { datasetId: draft.branchId },
    { branchId: datasetId },
    { branch: 'main' },
    { commit: { ...report.commit, inserted: '1' } },
    { commit: { ...report.commit, inserted: undefined } },
    { commit: { ...report.commit, deleted: undefined } },
    { commit: { ...report.commit, inserted: null, deleted: null } },
    // a report without the counts keeps every other check
    { commit: { seq: 4, parent: 2 } },
    { commit: { seq: 3, parent: 3 } },
    { commit: { seq: 4, parent: 3 }, changes: { ...changes, truncated: true } },
    { commit: { seq: 4, parent: 3 }, datasetId: draft.branchId },
    { commit: { ...report.commit, parent: 2 } },
    { commit: { ...report.commit, seq: 3 } },
    { changes: undefined },
    { changes: { ...changes, total: '1' } },
    { changes: { ...changes, truncated: true } },
    { changes: { ...changes, quads: [{ ...quad, graph: 3 }] } },
    { changes: { ...changes, quads: [{ ...quad, op: '-' }] } },
    { validation: { status: 'rejected' } },
    { validation: { status: 'warned', results: [null] } },
    { validation: { status: 'invalid' } },
    { storage: { status: 'refused' } },
    { precondition: { status: 'failed' } },
  ])('rejects an inconsistent preview %j', async (over) => {
    vi.stubGlobal('fetch', async () => Response.json({ ...report, ...over }, { headers }));
    await expect(preview()).rejects.toThrow();
  });

  it.each([
    ['Sparkles-Dry-Run', ''],
    ['Sparkles-Dry-Run-Outcome', 'rejected'],
    ['Content-Type', 'text/html'],
    ['Sparkles-Commit', '03'],
  ])('checks the preview header %s', async (key, value) => {
    vi.stubGlobal('fetch', async () =>
      Response.json(report, { headers: { ...headers, [key]: value } }),
    );
    await expect(preview()).rejects.toThrow();
  });

  it('refuses a commit report under a different HTTP status', async () => {
    vi.stubGlobal('fetch', async () => Response.json(report, { status: 202, headers }));
    await expect(preview()).rejects.toThrow();
  });

  it.each([
    [true, 5, 2, 200],
    [true, 3, 3, 200],
    [false, 5, 3, 200],
    [true, 5, 3, 201],
  ] as const)(
    'refuses committed=%s seq=%s parent=%s status=%s',
    async (committed, seq, parent, status) => {
      const response = Response.json(
        { dataset: 'ds', datasetId, committed, commit: { seq, parent } },
        { status, headers: { ...draftHeaders, 'Sparkles-Commit': String(seq) } },
      );
      await expect(confirmedReceipt('ds@draft', draft, response)).rejects.toThrow();
    },
  );

  it('checks the parent without assuming consecutive commit numbers', async () => {
    const body = { dataset: 'ds', datasetId, committed: true, commit: { seq: 5, parent: 3 } };
    const response = Response.json(body, { headers: { ...draftHeaders, 'Sparkles-Commit': '5' } });
    expect(await confirmedReceipt('ds@draft', draft, response)).toEqual(body);
  });

  it('requires an unambiguous, healthy branch row, including at head zero', async () => {
    const row = { name: 'draft', id: draft.branchId, head: 0 };
    const read = (branches: unknown) => {
      vi.stubGlobal('fetch', async () => Response.json({ dataset: 'ds', datasetId, branches }));
      return branchRevision('ds@draft', new AbortController().signal);
    };
    expect(await read([row])).toEqual({ ...draft, commit: 0 });
    for (const rows of [
      [row, row],
      [{ ...row, broken: true }],
      [{ ...row, id: [row.id] }],
      [{ ...row, head: 2 ** 53 }],
      null,
    ])
      await expect(read(rows)).rejects.toThrow(/Refresh/);
  });
});
