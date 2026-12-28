import ox from 'oxigraph';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError, type SparklesResult, type Term } from './api';
import { changed } from './reviewed-revision';
import {
  ANSWER_LIMIT,
  CLAIM_PREVIEW_ONLY,
  bucket,
  candidatesQuery,
  compareAnswers,
  COMPARISON_ENDED,
  confirmWithdrawal,
  failureOf,
  graphFactsQuery,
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

  it('does not take a premise as remaining when the deletions are cut', () => {
    const cut = evidence({ complete: false, touches: (n) => n.graph === G || null });
    expect(verdict(why([tree(leaf(G)), tree(leaf('urn:h'))]), cut)).toBe('unknown');
    expect(verdict(why([tree(leaf('urn:h'))]), cut)).toBe('unknown');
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
         <urn:rendition> a <urn:x-sparkles:TextRendition> ; <urn:x-sparkles:length> 10 ; prov:wasDerivedFrom <urn:one> .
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

  const loaded = (trig: string) => {
    const s = new ox.Store();
    s.load(
      `PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
       PREFIX prov: <http://www.w3.org/ns/prov#>
       PREFIX spk: <urn:x-sparkles:>
       ${trig}`,
      { format: 'application/trig' },
    );
    return s;
  };
  const cited = (r: string, o: string, from: string) =>
    `<urn:ana> <urn:on> <urn:${o}> . <urn:${r}> rdf:reifies <<( <urn:ana> <urn:on> <urn:${o}> )>> ;
      prov:wasDerivedFrom ${from} .`;
  const support = (s: ox.Store, iri: string) =>
    rows(s, sourceFactsQuery(iri))
      .map((r) =>
        [r.get('g')!, r.get('o')!, r.get('supported')!, r.get('elsewhere')!]
          .map((t) => t.value.replace('urn:', ''))
          .join(' '),
      )
      .sort();

  it('does not count a copy that the same withdrawal deletes', () => {
    const s = loaded(`
      GRAPH <urn:g1> { ${cited('a1', 'gone', '<urn:one>')} ${cited('b1', 'kept', '<urn:one>')} }
      GRAPH <urn:g2> { ${cited('a2', 'gone', '<urn:one>')} ${cited('b2', 'kept', '<urn:one>, <urn:two>')} }`);
    expect(support(s, 'urn:one')).toEqual([
      'g1 gone false false',
      'g1 kept false true',
      'g2 gone false false',
      'g2 kept true false',
    ]);
    withdraw(s, 'urn:one');
    const left = s.match(null, ox.namedNode('urn:on'), null, null);
    expect(left.map((q) => `${q.graph.value} ${q.object.value}`)).toEqual(['urn:g2 urn:kept']);
  });

  it('discounts only the passages of a rendition the source owns', () => {
    const legacy = '<urn:legacy:document#char=1,3>';
    const trig = `GRAPH <urn:m> {
      ${cited('r1', 'legacy', `<urn:one>, ${legacy}`)}
      ${cited('r2', 'span', '<urn:one>, <urn:rend#char=0,4>')}
      ${cited('r3', 'spanonly', '<urn:rend#char=5,9>')}
      ${cited('r4', 'shared', '<urn:one>, <urn:both#char=0,4>')}
      ${cited('r5', 'other', '<urn:one>, <urn:rend2#char=0,4>')}
      <urn:rend> a spk:TextRendition ; <urn:x-sparkles:length> 10 ; prov:wasDerivedFrom <urn:one> .
      <urn:both> a spk:TextRendition ; <urn:x-sparkles:length> 10 ; prov:wasDerivedFrom <urn:one>, <urn:two> .
      <urn:rend2> a spk:TextRendition ; <urn:x-sparkles:length> 10 ; prov:wasDerivedFrom <urn:two> .
    }`;
    const s = loaded(trig);
    expect(support(s, 'urn:one')).toEqual([
      'm legacy true false',
      'm other true false',
      'm shared true false',
      'm span false false',
      'm spanonly false false',
    ]);
    withdraw(s, 'urn:one');
    expect(facts(s)).toEqual(['legacy', 'other', 'shared']);
    // the passages of a source withdrawn earlier support nothing either
    withdraw(s, 'urn:two');
    expect(facts(s)).toEqual(['legacy']);
    withdraw(s, 'urn:legacy:document#char=1,3');
    expect(facts(s)).toEqual([]);
  });

  it('reads a passage only inside the recorded length of its rendition', () => {
    const cite = (o: string, range: string) =>
      cited(`r-${o}`, o, `<urn:one>, <urn:rend#char=${range}>`);
    const s = loaded(`
      GRAPH <urn:m> {
        ${cite('inside', '0,10')} ${cite('outside', '10,20')} ${cite('past', '5,11')}
        ${cite('empty', '4,4')}
        ${cited('u', 'nolength', '<urn:one>, <urn:bare#char=0,4>')}
        ${cited('v', 'only-outside', '<urn:rend#char=10,20>')}
        <urn:rend> a spk:TextRendition ; spk:length 10 ; prov:wasDerivedFrom <urn:one> .
        <urn:bare> a spk:TextRendition ; prov:wasDerivedFrom <urn:one> .
      }`);
    // an unregistered fragment is an opaque source of its own
    expect(support(s, 'urn:one')).toEqual([
      'm empty true false',
      'm inside false false',
      'm nolength true false',
      'm outside true false',
      'm past true false',
    ]);
    withdraw(s, 'urn:one');
    expect(facts(s)).toEqual(['empty', 'nolength', 'only-outside', 'outside', 'past']);
  });

  it('reads the owner of a rendition from either record, in any graph', () => {
    const s = loaded(`
      GRAPH <urn:m> {
        ${cited('r1', 'named', '<urn:one>, <urn:rend#char=0,4>')}
        ${cited('r2', 'passage', '<urn:rend#char=0,4>')}
        ${cited('r3', 'shared', '<urn:one>, <urn:both#char=0,4>')}
      }
      GRAPH <urn:docs> {
        <urn:one> spk:rendition <urn:rend>, <urn:both> . <urn:two> spk:rendition <urn:both> .
        <urn:rend> a spk:TextRendition ; spk:length 10 .
        <urn:both> a spk:TextRendition ; spk:length 10 ; prov:wasDerivedFrom <urn:one> .
      }`);
    expect(support(s, 'urn:one')).toEqual([
      'm named false false',
      'm passage false false',
      'm shared true false',
    ]);
    withdraw(s, 'urn:one');
    expect(facts(s)).toEqual(['shared']);
  });

  it('asks each fact whether what remains is independent', () => {
    const s = loaded(`
      GRAPH <urn:m> {
        ${cited('base', 'base', '<urn:one>')}
        ${cited('a1', 'rests', '<urn:one>')} ${cited('a2', 'rests', '<urn:base>')}
        ${cited('b1', 'chain', '<urn:one>')} ${cited('b2', 'chain', '<urn:a2>')}
        ${cited('c1', 'stands', '<urn:one>')} ${cited('c2', 'stands', '<urn:base>')}
        ${cited('c3', 'stands', '<urn:two>')}
        ${cited('d1', 'copied', '<urn:one>')}
      }
      GRAPH <urn:n> { ${cited('d2', 'copied', '<urn:base>')} }`);
    // the derivation of a copy crosses into the graph of the fact it rests on
    const found = rows(s, sourceFactsQuery('urn:one')).map((r) =>
      ['o', 'supported', 'elsewhere', 'independent'].map((v) => r.get(v)!.value).join(' '),
    );
    expect(found.sort()).toEqual([
      'urn:base false false false',
      'urn:chain true false false',
      'urn:copied false true false',
      'urn:rests true false false',
      'urn:stands true false true',
    ]);
  });

  it('leaves a derivation that crosses graphs unknown', () => {
    const verdict = (...graphs: string[]) => {
      const found = rows(loaded(graphs.join('\n')), sourceFactsQuery('urn:one'));
      const row = found.find(
        (r) => r.get('o')!.value === 'urn:chain' && r.get('g')!.value === 'urn:m',
      )!;
      return ['supported', 'elsewhere', 'independent'].map((v) => row.get(v)!.value).join(' ');
    };
    const m = (...more: string[]) =>
      `GRAPH <urn:m> { ${cited('base', 'base', '<urn:one>')}
        ${cited('b1', 'chain', '<urn:one>')} ${more.join(' ')} }`;
    const b2 = cited('b2', 'chain', '<urn:a2>');
    const a2 = cited('a2', 'rests', '<urn:base>');
    // b2 in m, a2 in n and base in m
    expect(verdict(m(b2), `GRAPH <urn:n> { ${a2} }`)).toBe('true false false');
    // the step out of the graph comes later in the chain
    const later = cited('a2', 'rests', '<urn:a3>');
    const a3 = cited('a3', 'later', '<urn:base>');
    expect(verdict(m(b2, later), `GRAPH <urn:n> { ${a3} }`)).toBe('true false false');
    // the derivation of a copy in another graph crosses back
    expect(verdict(m(a2), `GRAPH <urn:n> { ${b2} }`)).toBe('false true false');
    // other support that stays in the graph and avoids the source still counts
    const b3 = cited('b3', 'chain', '<urn:two>');
    expect(verdict(m(b2, b3), `GRAPH <urn:n> { ${a2} }`)).toBe('true false true');
    // a citation of a document in another graph is no derivation
    const doc = `GRAPH <urn:n> { <urn:b3> prov:wasDerivedFrom <urn:three> }`;
    expect(verdict(m(b3), doc)).toBe('true false true');
  });

  it('checks the derivation of a copy in the default graph', () => {
    // this store has no name for its default graph, so a graph of that name stands in for it
    const verdict = (inDefault: string, inM = '') => {
      const s = loaded(`
        GRAPH <urn:m> { ${cited('base', 'base', '<urn:one>')} ${cited('b1', 'chain', '<urn:one>')} ${inM} }
        GRAPH <urn:x-arq:DefaultGraph> { ${inDefault} }`);
      const row = rows(s, sourceFactsQuery('urn:one')).find(
        (r) => r.get('o')!.value === 'urn:chain' && r.get('g')!.value === 'urn:m',
      )!;
      return ['supported', 'elsewhere', 'independent'].map((v) => row.get(v)!.value).join(' ');
    };
    const a2 = cited('a2', 'rests', '<urn:base>');
    const b2 = cited('b2', 'chain', '<urn:a2>');
    const tied = 'false true false';
    // b2 in the default graph, a2 and base in m
    expect(verdict(b2, a2)).toBe(tied);
    expect(verdict(cited('b2', 'chain', '<urn:base>'))).toBe(tied);
    expect(verdict(`${b2} ${a2}`)).toBe(tied);
    // the copy, or a fact it derives from, cites only the withdrawn source
    expect(verdict(cited('b2', 'chain', '<urn:one>'))).toBe(tied);
    expect(verdict(`${b2} ${cited('a2', 'rests', '<urn:one>')}`)).toBe(tied);
    // a plain statement, another source and a derivation from a standing fact are support
    const stands = 'false true true';
    expect(verdict('<urn:ana> <urn:on> <urn:chain> .')).toBe(stands);
    expect(verdict(`${b2} ${cited('b3', 'chain', '<urn:two>')}`, a2)).toBe(stands);
    expect(verdict(`${b2} ${cited('a2', 'rests', '<urn:two>')}`)).toBe(stands);
  });

  it('lists the facts of a graph and the copies that remain', () => {
    const s = loaded(`
      GRAPH <urn:g1> { <urn:a> <urn:p> <urn:b>, <urn:c> }
      GRAPH <urn:g2> { <urn:a> <urn:p> <urn:c> }
      GRAPH <urn:x-sparkles:inferred> { <urn:a> <urn:p> <urn:b> }`);
    const found = rows(s, graphFactsQuery('urn:g1'));
    expect(found.map((r) => [r.get('o')!.value, r.get('elsewhere')!.value]).sort()).toEqual([
      ['urn:b', 'false'],
      ['urn:c', 'true'],
    ]);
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

const version = { version: 1, digest: 'sha256:v1', created: '' };

type Server = {
  head?: number;
  removed?: WhyTriple[];
  removedCount?: number;
  inferred?: number;
  refuseDiff?: boolean;
  stale?: boolean | null;
  leafGraph?: string;
  queries?: { name: string; kind?: string; parameters?: object; version?: object }[];
  /** The facts of the graph, the version of a query's text and the state a read reports. */
  facts?: number;
  source?: { facts: [string, boolean, boolean, boolean][]; resting: string[] };
  definition?: (name: string) => object;
  served?: (path: string) => object;
  draftId?: string;
  claim?: object;
  onapply?: () => Response;
};

/** Answers the routes a withdrawal reads, and records each request. */
function serve(o: Server = {}) {
  const s = {
    head: 3,
    removed: [],
    inferred: 1,
    stale: false,
    facts: 1,
    leafGraph: G,
    draftId,
    ...o,
    queries: (o.queries ?? []).map((q) => ({ version, ...q })),
  };
  const calls: { path: string; body: string; headers: Headers }[] = [];
  let draft = '';
  const json = (body: unknown, headers: Record<string, string> = {}, status = 200) =>
    Response.json(body, { status, headers });
  vi.stubGlobal('fetch', async (path: string, init: RequestInit = {}) => {
    const body = String(init.body ?? '');
    const headers = new Headers(init.headers);
    calls.push({ path, body, headers });
    init.signal?.throwIfAborted();
    if (path === '/api/v1/datasets/ds/branches') {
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
      const branches = draft ? [main, { name: draft, id: s.draftId, head: s.head + 1 }] : [main];
      return json({ dataset: 'ds', datasetId, branches });
    }
    if (path === '/api/v1/datasets/ds/reasoning')
      return json(
        s.inferred || s.stale !== false || s.removed.length
          ? { profile: 'rdfs', inferred: s.inferred, head: s.head, commit: s.head, stale: s.stale }
          : { reasoning: null, head: s.head },
      );
    if (path === '/api/v1/datasets/ds/reasoning/explain')
      return json(why([tree(leaf(s.leafGraph))]).explanation);
    if (path === '/api/v1/datasets/ds/stored-queries') return json({ queries: s.queries });
    if (path.startsWith('/api/v1/datasets/ds/stored-queries/')) {
      const name = path.split('/').at(-1)!;
      return json({ name, query: 'SELECT ?x { ?x ?p ?o }', version, ...s.definition?.(name) });
    }
    if (path.includes('/sparql')) {
      if (body.includes('urn:x-sparkles:inferred> { ?s ?p ?o }')) {
        const t = triple('urn:kept');
        return json({
          vars: ['s', 'p', 'o'],
          rows: [[t.s, t.p, t.o]],
          meta: { totalRows: 1, sentRows: 1 },
        });
      }
      const bool = (value: boolean) => ({ type: 'literal', value: String(value) });
      if (s.source && body.includes('prov:wasDerivedFrom')) {
        const cell = (name: string) => {
          const t = triple(name);
          return [uri(G), t.s, t.p, t.o];
        };
        const facts = body.includes('?independent');
        return json({
          vars: ['g', 's', 'p', 'o', ...(facts ? ['supported', 'elsewhere', 'independent'] : [])],
          rows: facts
            ? s.source.facts.map(([name, ...flags]) => [...cell(name), ...flags.map(bool)])
            : s.source.resting.map(cell),
          meta: {},
        });
      }
      if (body.includes('?elsewhere')) {
        const rows = Array.from({ length: s.facts }, (_, i) => {
          const t = triple(`urn:fact${i}`);
          return [t.s, t.p, t.o, { type: 'literal', value: String(i % 2 === 1) }];
        });
        return json({ vars: ['s', 'p', 'o', 'elsewhere'], rows, meta: {} });
      }
      const onDraft = path.startsWith('/ds@');
      const state = {
        commit: onDraft ? s.head + 1 : s.head,
        datasetId: onDraft ? draftId : datasetId,
        ...s.served?.(path),
      };
      return json(result(onDraft ? ['urn:a'] : ['urn:a', 'urn:b'], state));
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
          commit: { seq: s.head + 1, parent: s.head, inserted: 0, deleted: s.facts },
          changes: {
            limit: 200,
            total: s.facts,
            truncated: s.facts > 200,
            quads: Array.from({ length: Math.min(200, s.facts) }, (_, i) =>
              i ? { ...quad, subject: `<urn:leaf${i}>` } : quad,
            ),
          },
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
  return { calls, set: (over: Partial<Server>) => Object.assign(s, over) };
}

const live = () => new AbortController().signal;
const yes = () => true;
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
    expect(bucket(p, 'lost').total).toBe(1 + 9);
    // the derivation of the examined one uses the graph, and the diff is cut
    expect(verdicts(p, 'inference')['urn:kept']).toBe('unknown');
    expect(bucket(p, 'unknown').total).toBe(1 + 498);
    expect(bucket(p, 'survives').total).toBe(0);
  });

  it('does not read a cut list of deletions as proof that a premise stays', async () => {
    const source = { kind: 'source' as const, iri: 'urn:s' };
    const of = async (facts: number) => {
      serve({ removed: [triple('urn:gone')], removedCount: 9, facts, leafGraph: 'urn:h' });
      return verdicts(await previewWithdrawal('ds', source, live()), 'inference')['urn:kept'];
    };
    expect(await of(300)).toBe('unknown');
    // a whole list shows that the only derivation avoids the source
    expect(await of(2)).toBeUndefined();
  });

  it('does not read absence from a cut list of resting facts as support', async () => {
    const resting = Array.from({ length: 101 }, (_, i) => `urn:rest${i}`);
    serve({
      inferred: 0,
      source: {
        facts: [
          ['urn:open', true, false, false],
          ['urn:copied', false, true, false],
          ['urn:kept', true, false, true],
          ['urn:rest0', true, false, true],
          ['urn:gone', false, false, false],
        ],
        resting,
      },
    });
    const p = await previewWithdrawal('ds', { kind: 'source', iri: 'urn:s' }, live());
    const found = verdicts(p, 'fact');
    expect(found).toMatchObject({
      'urn:open': 'unknown',
      'urn:copied': 'unknown',
      'urn:kept': 'survives',
      'urn:gone': 'lost',
      // a fact has one verdict, whichever list names it
      'urn:rest0': 'survives',
      'urn:rest1': 'unknown',
    });
    expect(p.items.filter((i) => i.triple?.s.value === 'urn:rest0')).toHaveLength(1);
    expect(bucket(p, 'unknown').open).toBe(true);
  });

  it('lists the facts of a graph and counts the ones it leaves out', async () => {
    serve({ inferred: 0, facts: 101 });
    const p = await previewWithdrawal('ds', graph, live());
    expect(bucket(p, 'lost').total).toBe(50);
    expect(bucket(p, 'survives').total).toBe(50);
    serve({ inferred: 0, facts: 5 });
    const small = await previewWithdrawal('ds', graph, live());
    expect(verdicts(small, 'fact')['urn:fact1']).toBe('survives');
    expect(bucket(small, 'lost').total).toBe(3);
    expect(bucket(p, 'unknown').total).toBe(1);
  });

  it('reports losses when no inference was recorded, and stale coverage as unknown', async () => {
    serve({ inferred: 0, removed: [triple('urn:gone')] });
    const p = await previewWithdrawal('ds', graph, live());
    expect(verdicts(p, 'inference')).toMatchObject({ 'urn:gone': 'lost' });
    serve({ inferred: 0, stale: true });
    const stale = await previewWithdrawal('ds', graph, live());
    expect(bucket(stale, 'unknown').open).toBe(true);
    expect(isIncomplete(stale)).toBe(true);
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
      if (path === '/api/v1/datasets/ds/stored-queries') server.set({ head: 4 });
      return stub(path, init);
    });
    const e = await previewWithdrawal('ds', graph, live()).catch((x: unknown) => x);
    expect(failureOf(e).state).toBe('stale');
  });

  it('previews a claim with its projections and dependents', async () => {
    const server = serve({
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
    // its route cannot check the branch identity, so nothing is written, on a draft either
    expect(p).toMatchObject({ canApply: false, blocked: CLAIM_PREVIEW_ONLY });
    const calls = server.calls.length;
    expect(await confirmWithdrawal('ds', p, live(), yes)).toMatchObject({
      ok: false,
      failure: { state: 'unsupported' },
    });
    await expect(compareAnswers('ds', p, live(), yes, () => {})).rejects.toThrow('draft branch');
    expect(server.calls).toHaveLength(calls);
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
    const done = await compareAnswers('ds', p, live(), yes, (name) => (draft = name));
    expect(draft).toMatch(/^withdrawal-/);
    expect(verdicts(done, 'answer')).toEqual({ all: 'lost', 'by-id': 'unknown' });
    const applied = server.calls.filter((c) => c.headers.get('Content-Type') === APPLY);
    expect(applied.map((c) => c.path)).toEqual([`/ds@${draft}/update?receipt=true`]);
    // the draft's stored inferences predate the withdrawal
    expect(server.calls.find((c) => c.path.startsWith(`/ds@${draft}/sparql`))!.path).toContain(
      'reasoning=demand',
    );
  });

  it('reads every state at its commit', async () => {
    const server = serve({ inferred: 0, queries: [{ name: 'all' }] });
    const p = await previewWithdrawal('ds', graph, live());
    await compareAnswers('ds', p, live(), yes, () => {});
    const reads = server.calls.filter((c) => c.body === 'SELECT ?x { ?x ?p ?o }');
    expect(reads.map((c) => /at=commit(?::|%3A)(\d+)/.exec(c.path)?.[1])).toEqual(['3', '3', '4']);
  });

  it('is unknown when a read, a query or its inferences are not those compared', async () => {
    const answer = async (over: Partial<Server>, during: Partial<Server> = {}) => {
      const server = serve({ inferred: 0, queries: [{ name: 'all' }], ...over });
      const p = await previewWithdrawal('ds', graph, live());
      const done = await compareAnswers('ds', p, live(), yes, () => server.set(during));
      return done.items.find((i) => i.kind === 'answer')!;
    };
    expect((await answer({})).verdict).toBe('lost');
    const wrong = { verdict: 'unknown', reason: expect.stringContaining('which state') };
    expect(
      await answer({ served: (path) => (path[3] === '@' ? { commit: 9 } : {}) }),
    ).toMatchObject(wrong);
    expect(
      await answer({ served: (path) => (path[3] === '@' ? { datasetId: 'x' } : {}) }),
    ).toMatchObject(wrong);
    const moved = { verdict: 'unknown', reason: expect.stringContaining('query changed') };
    const v2 = { version: 2, digest: 'sha256:v2', created: '' };
    expect(await answer({ definition: () => ({ version: v2 }) })).toMatchObject(moved);
    // the listing after the reads names another version
    expect(await answer({}, { queries: [{ name: 'all', version: v2 }] })).toMatchObject(moved);
  });

  it('is unknown when an answer used stale inferences', async () => {
    serve({ inferred: 0, queries: [{ name: 'all' }] });
    const p = await previewWithdrawal('ds', graph, live());
    const stub = globalThis.fetch;
    vi.stubGlobal('fetch', async (path: string, init: RequestInit) => {
      const res = await stub(path, init);
      if (path.includes('/sparql')) res.headers.set('Sparkles-Inferences', 'stale');
      return res;
    });
    const done = await compareAnswers('ds', p, live(), yes, () => {});
    expect(done.items.find((i) => i.kind === 'answer')).toMatchObject({
      verdict: 'unknown',
      reason: expect.stringContaining('out of date'),
    });
  });

  it('gives no verdict when the draft branch was replaced', async () => {
    const server = serve({ inferred: 0, queries: [{ name: 'all' }] });
    const p = await previewWithdrawal('ds', graph, live());
    await expect(
      compareAnswers('ds', p, live(), yes, () => server.set({ draftId: datasetId })),
    ).rejects.toThrow('removed or replaced');
  });

  it('writes nothing more once the access ends', async () => {
    const server = serve({ inferred: 0, queries: [{ name: 'all' }] });
    const p = await previewWithdrawal('ds', graph, live());
    const stub = globalThis.fetch;
    let may = true;
    let ends = 'GET';
    vi.stubGlobal('fetch', async (path: string, init: RequestInit = {}) => {
      const res = await stub(path, init);
      if (path.endsWith('/branches') && (init.method ?? 'GET') === ends) may = false;
      return res;
    });
    const draft = vi.fn();
    const compare = () => compareAnswers('ds', p, live(), () => may, draft);
    // during the read of the head, no branch is created
    await expect(compare()).rejects.toThrow(COMPARISON_ENDED);
    expect(draft).not.toHaveBeenCalled();
    // during the creation of the branch, nothing is withdrawn on it
    [may, ends] = [true, 'POST'];
    await expect(compare()).rejects.toThrow(COMPARISON_ENDED);
    expect(draft).toHaveBeenCalledOnce();
    expect(server.calls.filter((c) => c.headers.get('Content-Type') === APPLY)).toEqual([]);
  });

  it('leaves queries past the limit unknown', async () => {
    const queries = Array.from({ length: ANSWER_LIMIT + 1 }, (_, i) => ({ name: `q${i}` }));
    serve({ inferred: 0, queries });
    const p = await previewWithdrawal('ds', graph, live());
    const done = await compareAnswers('ds', p, live(), yes, () => {});
    expect(bucket(done, 'lost').total).toBe(1 + ANSWER_LIMIT);
    expect(verdicts(done, 'answer')[`q${ANSWER_LIMIT}`]).toBe('unknown');
  });
});

describe('confirming', () => {
  const applies = (server: ReturnType<typeof serve>) =>
    server.calls.filter((c) => c.headers.get('Content-Type') === APPLY);

  it('sends the previewed update under the previewed revision', async () => {
    const server = serve();
    const p = await previewWithdrawal('ds', graph, live());
    expect(await confirmWithdrawal('ds', p, live(), yes)).toEqual({ ok: true, commit: 4 });
    const [sent] = applies(server);
    expect(sent.headers.get('If-Match')).toBe(`W/"${datasetId}:3:ttl"`);
    expect(JSON.parse(sent.body)).toEqual({ applyUpdate: 'DROP GRAPH <urn:g>', datasetId });
  });

  it('writes nothing when the head has moved', async () => {
    const server = serve();
    const p = await previewWithdrawal('ds', graph, live());
    server.set({ head: 4 });
    expect(await confirmWithdrawal('ds', p, live(), yes)).toMatchObject({
      ok: false,
      uncertain: false,
      failure: { state: 'stale' },
    });
    expect(applies(server)).toHaveLength(0);
  });

  it('writes nothing when the access ends while the head is read', async () => {
    const server = serve();
    const p = await previewWithdrawal('ds', graph, live());
    let may = true;
    const stub = globalThis.fetch;
    vi.stubGlobal('fetch', async (path: string, init: RequestInit) => {
      const res = await stub(path, init);
      if (path.endsWith('/branches')) may = false;
      return res;
    });
    expect(await confirmWithdrawal('ds', p, live(), () => may)).toMatchObject({
      ok: false,
      uncertain: false,
      failure: { state: 'unauthorized' },
    });
    expect(applies(server)).toHaveLength(0);
  });

  it('tells a refusal from an unconfirmed write', async () => {
    const server = serve();
    const p = await previewWithdrawal('ds', graph, live());
    server.set({ onapply: () => Response.json({ error: 'moved' }, { status: 412 }) });
    expect(await confirmWithdrawal('ds', p, live(), yes)).toMatchObject({
      uncertain: false,
      failure: { state: 'stale' },
    });
    server.set({
      onapply: () => {
        throw new TypeError('network');
      },
    });
    expect(await confirmWithdrawal('ds', p, live(), yes)).toMatchObject({ uncertain: true });
  });
});
