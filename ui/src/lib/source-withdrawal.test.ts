import ox from 'oxigraph';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError, type SparklesResult, type Term } from './api';
import { changed } from './reviewed-revision';
import {
  ANSWER_LIMIT,
  bucket,
  candidatesQuery,
  compareAnswers,
  confirmWithdrawal,
  failureOf,
  isIncomplete,
  judgeAnswer,
  judgeInference,
  parseTriple,
  previewWithdrawal,
  restingFactsQuery,
  sourceFactsQuery,
  targetProblem,
  withdrawalUpdate,
  type InferenceEvidence,
  type WithdrawalPreview,
} from './source-withdrawal';
import { tripleKey, type Derivation, type Explanation, type WhyTriple } from './why';

afterEach(() => vi.unstubAllGlobals());

const uri = (value: string): Term => ({ type: 'uri', value });
const triple = (s: string, o = 'urn:C'): WhyTriple => ({ s: uri(s), p: uri('urn:p'), o: uri(o) });
const G = 'urn:g';

let id = 0;
const leaf = (graph: string, over: Partial<Derivation> = {}): Derivation => ({
  id: ++id,
  triple: triple('urn:leaf'),
  kind: 'asserted',
  depth: 0,
  graph,
  ...over,
});
const tree = (...premises: Derivation[]): Derivation => ({
  id: ++id,
  triple: triple('urn:x'),
  kind: 'derived',
  depth: 1,
  premises,
});
const why = (trees: Derivation[], over: Partial<Explanation> = {}) => ({
  ok: true as const,
  explanation: {
    mode: 'why' as const,
    entailed: true as const,
    commit: 3,
    source: 'materialized' as const,
    trees,
    more: false,
    stale: false,
    ...over,
  },
});

describe('judging an inference', () => {
  const evidence = (over: Partial<InferenceEvidence> = {}): InferenceEvidence => ({
    removed: new Set(),
    complete: true,
    touches: (n) => n.graph === G,
    ...over,
  });
  const verdict = (
    ...[w, e = evidence()]: [Parameters<typeof judgeInference>[1], InferenceEvidence?]
  ) => judgeInference(triple('urn:x'), w, e)?.verdict;

  it('is lost when the diff removes it, whatever its derivations say', () => {
    const removed = new Set([tripleKey(triple('urn:x'))]);
    expect(verdict(why([tree(leaf('urn:h'))]), evidence({ removed }))).toBe('lost');
  });

  it('survives through a derivation that avoids the target, or a complete diff', () => {
    const partial = evidence({ complete: false });
    expect(verdict(why([tree(leaf(G)), tree(leaf('urn:h'))]), partial)).toBe('survives');
    expect(verdict(why([tree(leaf(G))]))).toBe('survives');
  });

  it('is unknown when the evidence is cut, stale or missing', () => {
    const partial = evidence({ complete: false });
    expect(verdict(why([tree(leaf(G))]), partial)).toBe('unknown');
    expect(verdict(why([tree(leaf(G))], { more: true }), partial)).toBe('unknown');
    expect(
      verdict(why([tree(leaf(G)), tree(leaf('urn:h', { kind: 'unexplained' }))]), partial),
    ).toBe('unknown');
    expect(verdict(why([tree(leaf('urn:h', { kind: 'ref' }))]), partial)).toBe('unknown');
    for (const stale of [true, null])
      expect(verdict(why([tree(leaf('urn:h'))], { stale }))).toBe('unknown');
    expect(verdict({ ok: false, kind: 'budget', message: 'limit' })).toBe('unknown');
  });

  it('leaves out an inference whose every derivation avoids the target', () => {
    expect(judgeInference(triple('urn:x'), why([tree(leaf('urn:h'))]), evidence())).toBeNull();
    // more derivations exist, so its dependence is open, but it holds without the target
    expect(verdict(why([tree(leaf('urn:h'))], { more: true }))).toBe('survives');
  });
});

const result = (values: (string | Term)[], over: Record<string, unknown> = {}): SparklesResult =>
  ({
    queryType: 'SELECT',
    vars: ['x'],
    rows: values.map((v) => [typeof v === 'string' ? uri(v) : v]),
    meta: { totalRows: values.length, sentRows: values.length, status: 'complete', ...over },
  }) as unknown as SparklesResult;

describe('judging a registered answer', () => {
  const both = result(['urn:a', 'urn:b']);
  it('compares rows with their repeats and without their order', () => {
    expect(judgeAnswer(both, both, result(['urn:b', 'urn:a'])).verdict).toBe('survives');
    expect(judgeAnswer(both, both, result(['urn:a']))).toMatchObject({
      verdict: 'lost',
      reason: 'Loses 1 of 2 rows.',
      lostRows: [[uri('urn:b')]],
    });
    const twice = result(['urn:a', 'urn:a']);
    expect(judgeAnswer(twice, twice, result(['urn:a'])).verdict).toBe('lost');
    expect(judgeAnswer(both, both, result(['urn:a', 'urn:b', 'urn:c'])).reason).toContain(
      'gains 1 row',
    );
  });

  it('is unknown for a cut answer, an unstable read or blank nodes', () => {
    const cut = result(['urn:a'], { totalRows: null, status: 'stopped' });
    expect(judgeAnswer(cut, cut, cut).verdict).toBe('unknown');
    expect(judgeAnswer(both, both, result(['urn:a'], { totalRows: 9 })).verdict).toBe('unknown');
    expect(judgeAnswer(both, result(['urn:a']), result(['urn:a'])).verdict).toBe('unknown');
    const b = (value: string) => result([{ type: 'bnode', value }]);
    expect(judgeAnswer(b('x'), b('x'), b('y')).verdict).toBe('unknown');
  });

  it('compares a boolean', () => {
    const ask = (boolean: boolean) =>
      ({ queryType: 'ASK', boolean, meta: {} }) as unknown as SparklesResult;
    expect(judgeAnswer(ask(true), ask(true), ask(false)).verdict).toBe('lost');
    expect(judgeAnswer(ask(true), ask(true), ask(true)).verdict).toBe('survives');
  });
});

it('counts gaps in their own bucket and never closes an uncounted one', () => {
  const p = {
    items: [],
    gaps: [
      { verdict: 'unknown' as const, count: 7, reason: '' },
      { verdict: 'unknown' as const, count: null, reason: '' },
      { verdict: 'lost' as const, count: 2, reason: '' },
    ],
  };
  expect(bucket(p, 'unknown')).toMatchObject({ total: 7, open: true });
  expect(bucket(p, 'lost')).toMatchObject({ total: 2, open: false });
  expect(bucket(p, 'survives')).toMatchObject({ total: 0, open: false });
  expect(isIncomplete(p)).toBe(true);
  expect(isIncomplete({ items: [], gaps: [p.gaps[2]] })).toBe(false);
});

it('accepts only absolute IRIs, and no graph that Sparkles maintains', () => {
  expect(targetProblem({ kind: 'source', iri: 'https://example.org/n' })).toBe('');
  for (const iri of ['', 'relative', 'urn:a> . DROP ALL', 'urn:a b'])
    expect(targetProblem({ kind: 'source', iri })).not.toBe('');
  expect(targetProblem({ kind: 'graph', iri: 'urn:x-sparkles:inferred' })).not.toBe('');
});

it('drops a graph, and retracts the facts of a source with fixed provenance', () => {
  const stamp = { activity: 'urn:uuid:a', at: '2026-01-01T00:00:00Z' };
  expect(withdrawalUpdate({ kind: 'graph', iri: G }, stamp)).toBe('DROP GRAPH <urn:g>');
  const update = withdrawalUpdate({ kind: 'source', iri: 'urn:s' }, stamp);
  expect(update).toContain('prov:wasInvalidatedBy <urn:uuid:a>');
  expect(update).toContain('"2026-01-01T00:00:00Z"^^xsd:dateTime');
  expect(update).not.toContain('NOW()');
});

describe('the SPARQL of a source', () => {
  const store = () => {
    const s = new ox.Store();
    const reifier = (r: string, o: string, ...from: string[]) =>
      `<urn:ana> <urn:on> <urn:${o}> . <urn:${r}> rdf:reifies <<( <urn:ana> <urn:on> <urn:${o}> )>> ;
        prov:wasDerivedFrom ${from.map((f) => `<urn:${f}>`).join(', ')} .`;
    s.load(
      `PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
       PREFIX prov: <http://www.w3.org/ns/prov#>
       GRAPH <urn:m> {
         ${reifier('r1', 'alone', 'one', 'rendition#char=0,4')}
         ${reifier('r2', 'twice', 'one')} ${reifier('r3', 'twice', 'two')}
         ${reifier('r4', 'both', 'one', 'two')}
         ${reifier('r5', 'resting', 'r1')}
         ${reifier('r6', 'elsewhere', 'one')}
       }
       GRAPH <urn:n> { <urn:ana> <urn:on> <urn:elsewhere> }
       GRAPH <urn:x-sparkles:inferred> {
         <urn:ana> a <urn:Person> . <urn:other> a <urn:Person> . <urn:kai> <urn:knows> <urn:ana>
       }`,
      { format: 'application/trig' },
    );
    return s;
  };
  const rows = (s: ox.Store, query: string) => s.query(query) as Map<string, ox.Term>[];
  const facts = (s: ox.Store) =>
    s
      .match(ox.namedNode('urn:ana'), ox.namedNode('urn:on'), null, ox.namedNode('urn:m'))
      .map((q) => q.object.value.slice(4))
      .sort();
  const withdraw = (s: ox.Store, iri: string) =>
    s.update(
      withdrawalUpdate(
        { kind: 'source', iri },
        { activity: `${iri}-act`, at: '2026-01-01T00:00:00Z' },
      ),
    );

  it('names what else supports each fact, and what rests on it', () => {
    const s = store();
    const found = rows(s, sourceFactsQuery('urn:one')).map((r) => [
      r.get('o')!.value,
      r.get('supported')!.value,
      r.get('elsewhere')!.value,
    ]);
    expect(found.sort()).toEqual([
      ['urn:alone', 'false', 'false'],
      ['urn:both', 'true', 'false'],
      ['urn:elsewhere', 'false', 'true'],
      ['urn:twice', 'true', 'false'],
    ]);
    expect(rows(s, restingFactsQuery('urn:one')).map((r) => r.get('o')!.value)).toEqual([
      'urn:resting',
    ]);
  });

  it('retracts what only this source supports, and counts no withdrawn source as support', () => {
    const s = store();
    withdraw(s, 'urn:one');
    expect(facts(s)).toEqual(['both', 'resting', 'twice']);
    const both = rows(s, sourceFactsQuery('urn:two')).find((r) => r.get('o')!.value === 'urn:both');
    expect(both!.get('supported')!.value).toBe('false');
    withdraw(s, 'urn:two');
    expect(facts(s)).toEqual(['resting']);
    const size = s.size;
    withdraw(s, 'urn:two');
    expect(s.size).toBe(size);
  });

  it('finds the inferences that share a subject or an object with a deleted quad', () => {
    const found = rows(store(), candidatesQuery(['<urn:ana>'])).map((r) => r.get('s')!.value);
    expect(found.sort()).toEqual(['urn:ana', 'urn:kai']);
    expect(rows(store(), candidatesQuery(null))).toHaveLength(3);
  });
});

it('reads a projected triple', () => {
  expect(parseTriple('<urn:s> <urn:p> "a b"@en .')).toEqual({
    s: uri('urn:s'),
    p: uri('urn:p'),
    o: { type: 'literal', value: 'a b', 'xml:lang': 'en' },
  });
  expect(parseTriple('<<( <a> <b> <c> )>> <urn:p> <urn:o>')).toBeNull();
});

it('names each kind of failure', () => {
  const state = (e: unknown) => failureOf(e).state;
  expect(state(new Error(changed))).toBe('stale');
  expect(state(new ApiError(412, ''))).toBe('stale');
  expect(state(new ApiError(409, '', { code: 'head-changed' }))).toBe('stale');
  expect(state(new ApiError(403, ''))).toBe('unauthorized');
  expect(state(new ApiError(501, ''))).toBe('unsupported');
  expect(state(new ApiError(409, '', { code: 'unsupported-profile' }))).toBe('unsupported');
  expect(state(new Error('This server does not support safe update previews.'))).toBe(
    'unsupported',
  );
  expect(state(new ApiError(503, ''))).toBe('unavailable');
});

// --- against a stand-in server ------------------------------------------------------

const datasetId = '12345678-0000-4000-a000-000000000001';
const draftId = '12345678-0000-4000-a000-000000000002';
const digest = `sha256:${'a'.repeat(64)}`;
const APPLY = 'application/vnd.sparkles.update-apply+json';

type Server = {
  head?: number;
  removed?: WhyTriple[];
  removedCount?: number;
  inferred?: number;
  refuseDiff?: boolean;
  queries?: { name: string; kind?: string; parameters?: object }[];
  claim?: object;
  onapply?: () => Response;
};

/** Answers the routes a withdrawal reads, and records each request. */
function serve(o: Server = {}) {
  const s = { head: 3, removed: [], inferred: 1, queries: [], ...o };
  const calls: { path: string; body: string; headers: Headers }[] = [];
  let draft = '';
  const json = (body: unknown, headers: Record<string, string> = {}, status = 200) =>
    Response.json(body, { status, headers });
  vi.stubGlobal('fetch', async (path: string, init: RequestInit = {}) => {
    const body = String(init.body ?? '');
    const headers = new Headers(init.headers);
    calls.push({ path, body, headers });
    init.signal?.throwIfAborted();
    if (path === '/$/branches/ds') {
      if (init.method === 'POST') {
        draft = JSON.parse(body).name;
        return json({
          name: draft,
          id: draftId,
          head: s.head,
          from: { branch: 'main', branchId: datasetId, seq: s.head },
        });
      }
      const main = { name: 'main', id: datasetId, head: s.head };
      return json({ dataset: 'ds', datasetId, branches: [main] });
    }
    if (path === '/$/reason/ds')
      return json(
        s.inferred
          ? { profile: 'rdfs', inferred: s.inferred, head: s.head, commit: s.head, stale: false }
          : { reasoning: null, head: s.head },
      );
    if (path === '/$/reason/ds/explain') return json(why([tree(leaf(G))]).explanation);
    if (path === '/$/queries/ds') return json({ queries: s.queries });
    if (path.startsWith('/$/queries/ds/')) return json({ query: 'SELECT ?x { ?x ?p ?o }' });
    if (path.includes('/sparql')) {
      if (body.includes('urn:x-sparkles:inferred> { ?s ?p ?o }')) {
        const t = triple('urn:kept');
        return json({
          vars: ['s', 'p', 'o'],
          rows: [[t.s, t.p, t.o]],
          meta: { totalRows: 1, sentRows: 1 },
        });
      }
      return json(result(path.startsWith('/ds@') ? ['urn:a'] : ['urn:a', 'urn:b']));
    }
    if (path.endsWith('/claims/resolve'))
      return json({ resolved: [{ key: 'claim', record: { recordDigest: digest } }] });
    if (path.endsWith('/claims/dependents'))
      return json({
        commit: s.head,
        dependents: [],
        reports: [{ report: 'urn:report', graph: 'urn:reports', depth: 0 }],
      });
    if (path.endsWith('/claims/withdraw')) return json(s.claim);
    if (path.includes('/update')) {
      const onDraft = path.startsWith('/ds@');
      const identity = {
        'Sparkles-Dataset-Id': datasetId,
        ...(onDraft ? { 'Sparkles-Branch': draft, 'Sparkles-Branch-Id': draftId } : {}),
      };
      if (headers.get('Content-Type') === APPLY) {
        if (s.onapply && !onDraft) return s.onapply();
        return json(
          {
            dataset: 'ds',
            datasetId,
            committed: true,
            commit: { seq: s.head + 1, parent: s.head, inserted: 0, deleted: 1 },
          },
          { ...identity, 'Sparkles-Commit': String(s.head + 1) },
        );
      }
      const compare = path.includes('entailments=true');
      if (compare && s.refuseDiff)
        return json({ error: 'too large', code: 'reasoning-budget' }, {}, 422);
      const quad = {
        op: '-',
        subject: '<urn:leaf>',
        predicate: '<urn:p>',
        object: '<urn:C>',
        graph: '<urn:g>',
      };
      return json(
        {
          dataset: 'ds',
          datasetId,
          head: s.head,
          dryRun: true,
          committed: false,
          outcome: 'commit',
          wouldCommit: true,
          commit: { seq: s.head + 1, parent: s.head, inserted: 0, deleted: 1 },
          changes: { limit: 200, total: 1, truncated: false, quads: [quad] },
          ...(compare
            ? {
                entailments: {
                  removed: s.removedCount ?? s.removed.length,
                  sample: { added: [], removed: s.removed.map((t) => [t.s, t.p, t.o]) },
                  newFindings: [],
                  warnings: [],
                },
              }
            : {}),
        },
        {
          ...identity,
          'Sparkles-Commit': String(s.head),
          'Sparkles-Dry-Run': 'true',
          'Sparkles-Dry-Run-Outcome': 'commit',
          'Accept-Post': APPLY,
        },
      );
    }
    throw new Error(`Unexpected request ${path}`);
  });
  return { calls, set: (over: Server) => Object.assign(s, over) };
}

const live = () => new AbortController().signal;
const graph = { kind: 'graph' as const, iri: G };
const verdicts = (p: WithdrawalPreview, kind: string) =>
  Object.fromEntries(
    p.items.filter((i) => i.kind === kind).map((i) => [i.name ?? i.triple!.s.value, i.verdict]),
  );

describe('a preview', () => {
  it('splits inferences between the diff and their derivations, and writes nothing', async () => {
    const server = serve({ removed: [triple('urn:gone')], inferred: 2 });
    const p = await previewWithdrawal('ds', graph, live());
    expect(verdicts(p, 'inference')).toEqual({ 'urn:gone': 'lost', 'urn:kept': 'survives' });
    expect(p).toMatchObject({ removed: 1, canApply: true, blocked: '', gaps: [] });
    expect(isIncomplete(p)).toBe(false);
    expect(server.calls.some((c) => c.headers.get('Content-Type') === APPLY)).toBe(false);
  });

  it('keeps capped counts explicit', async () => {
    serve({ removed: [triple('urn:gone')], removedCount: 9, inferred: 500 });
    const p = await previewWithdrawal('ds', graph, live());
    expect(bucket(p, 'lost').total).toBe(9);
    // the derivation of the examined one uses the graph, and the diff is cut
    expect(verdicts(p, 'inference')['urn:kept']).toBe('unknown');
    expect(bucket(p, 'unknown').total).toBe(1 + 498);
    expect(bucket(p, 'survives').total).toBe(0);
  });

  it('falls back to a preview without the comparison and calls the inference unknown', async () => {
    serve({ refuseDiff: true });
    const p = await previewWithdrawal('ds', graph, live());
    expect(verdicts(p, 'inference')).toEqual({ 'urn:kept': 'unknown' });
    expect(p.notes.join(' ')).toContain('too large');
    expect(p.canApply).toBe(true);
  });

  it('refuses a state that moves while it reads', async () => {
    const server = serve();
    const stub = globalThis.fetch;
    vi.stubGlobal('fetch', async (path: string, init: RequestInit) => {
      if (path === '/$/queries/ds') server.set({ head: 4 });
      return stub(path, init);
    });
    const e = await previewWithdrawal('ds', graph, live()).catch((x: unknown) => x);
    expect(failureOf(e).state).toBe('stale');
  });

  it('previews a claim with its projections and dependents', async () => {
    serve({
      inferred: 0,
      claim: {
        commit: 3,
        committed: false,
        branchId: datasetId,
        withdrawals: [{ target: 'urn:claim', existing: false }],
        changed: {
          supportsEnded: ['urn:s1', 'urn:s2'],
          removed: [{ output: 'urn:out', triple: '<urn:s> <urn:p> <urn:o>' }],
        },
        dryRun: { wouldCommit: true, inserted: 2, deleted: 1, error: null },
      },
    });
    const p = await previewWithdrawal('ds', { kind: 'claim', iri: 'urn:claim' }, live());
    expect(verdicts(p, 'fact')).toEqual({ 'urn:s': 'lost' });
    expect(verdicts(p, 'report')).toEqual({ 'urn:report': 'unknown' });
    expect(p.notes[0]).toContain('1 ended support removed no projected triple');
  });
});

describe('registered answers', () => {
  it('runs each query on a draft that has the withdrawal', async () => {
    const server = serve({
      inferred: 1,
      queries: [
        { name: 'all', kind: 'SELECT' },
        { name: 'by-id', kind: 'SELECT', parameters: { id: { type: 'iri' } } },
        { name: 'write', kind: 'UPDATE' },
      ],
    });
    const p = await previewWithdrawal('ds', graph, live());
    expect(verdicts(p, 'answer')).toEqual({ all: 'unknown', 'by-id': 'unknown' });
    let draft = '';
    const done = await compareAnswers('ds', p, live(), (name) => (draft = name));
    expect(draft).toMatch(/^withdrawal-/);
    expect(verdicts(done, 'answer')).toEqual({ all: 'lost', 'by-id': 'unknown' });
    const applied = server.calls.filter((c) => c.headers.get('Content-Type') === APPLY);
    expect(applied.map((c) => c.path)).toEqual([`/ds@${draft}/update?receipt=true`]);
    // the draft's stored inferences predate the withdrawal
    expect(server.calls.find((c) => c.path.startsWith(`/ds@${draft}/sparql`))!.path).toContain(
      'reasoning=demand',
    );
  });

  it('leaves queries past the limit unknown', async () => {
    const queries = Array.from({ length: ANSWER_LIMIT + 1 }, (_, i) => ({ name: `q${i}` }));
    serve({ inferred: 0, queries });
    const p = await previewWithdrawal('ds', graph, live());
    const done = await compareAnswers('ds', p, live(), () => {});
    expect(bucket(done, 'lost').total).toBe(ANSWER_LIMIT);
    expect(verdicts(done, 'answer')[`q${ANSWER_LIMIT}`]).toBe('unknown');
  });
});

describe('confirming', () => {
  const applies = (server: ReturnType<typeof serve>) =>
    server.calls.filter((c) => c.headers.get('Content-Type') === APPLY);

  it('sends the previewed update under the previewed revision', async () => {
    const server = serve();
    const p = await previewWithdrawal('ds', graph, live());
    expect(await confirmWithdrawal('ds', p, live())).toEqual({ ok: true, commit: 4 });
    const [sent] = applies(server);
    expect(sent.headers.get('If-Match')).toBe(`W/"${datasetId}:3:ttl"`);
    expect(JSON.parse(sent.body)).toEqual({ applyUpdate: 'DROP GRAPH <urn:g>', datasetId });
  });

  it('writes nothing when the head has moved', async () => {
    const server = serve();
    const p = await previewWithdrawal('ds', graph, live());
    server.set({ head: 4 });
    expect(await confirmWithdrawal('ds', p, live())).toMatchObject({
      ok: false,
      uncertain: false,
      failure: { state: 'stale' },
    });
    expect(applies(server)).toHaveLength(0);
  });

  it('tells a refusal from an unconfirmed write', async () => {
    const server = serve();
    const p = await previewWithdrawal('ds', graph, live());
    server.set({ onapply: () => Response.json({ error: 'moved' }, { status: 412 }) });
    expect(await confirmWithdrawal('ds', p, live())).toMatchObject({
      uncertain: false,
      failure: { state: 'stale' },
    });
    server.set({
      onapply: () => {
        throw new TypeError('network');
      },
    });
    expect(await confirmWithdrawal('ds', p, live())).toMatchObject({ uncertain: true });
  });
});
