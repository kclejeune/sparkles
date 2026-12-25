import { describe, expect, it } from 'vitest';
import { render } from 'svelte/server';
import {
  ApiError,
  type DiffQuad,
  type EntailmentDiff,
  type GuardReport,
  type Term,
  type ValidationBaseline,
  type WriteValidation,
} from './api';
import ConsequenceDrawer from './components/ConsequenceDrawer.svelte';
import {
  candidateDerivation,
  consequencesOf,
  exactTerm,
  failureOf,
  movedHeads,
  proofOf,
  removedFact,
  shapeDelta,
  statementOf,
  tabCounts,
  type ConsequenceInput,
  type ConsequenceReport,
  type Facts,
} from './consequences';
import type { Derivation, WhyNotExplanation } from './why';

const RDF_TYPE = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#type';
const SUBCLASS = 'http://www.w3.org/2000/01/rdf-schema#subClassOf';
const uri = (value: string): Term => ({ type: 'uri', value });
const quad = (op: '+' | '-', s: string, p = 'urn:p', o = '<urn:o>'): DiffQuad => ({
  op,
  subject: `<${s}>`,
  predicate: `<${p}>`,
  object: o,
  graph: null,
});
const changes = (quads: DiffQuad[], total = quads.length) => ({
  total,
  truncated: total > quads.length,
  quads,
});
const diff = (over: Partial<EntailmentDiff> = {}): EntailmentDiff => ({
  entailmentDiffFormat: 1,
  from: { selector: 'before', commit: 7 },
  to: { selector: 'after', commit: 8 },
  added: 1,
  removed: 0,
  sample: { added: [[uri('urn:a'), uri(RDF_TYPE), uri('urn:C')]], removed: [] },
  byPredicate: {},
  byClass: {},
  newFindings: [],
  sampleTruncated: false,
  findingsComplete: true,
  warnings: [],
  ...over,
});
const report = (over: Partial<ConsequenceReport> = {}): ConsequenceReport => ({
  outcome: 'commit',
  head: 7,
  changes: changes([quad('-', 'urn:x'), quad('+', 'urn:a')]),
  entailments: diff(),
  ...over,
});
const input = (
  r: ConsequenceReport | null,
  over: Partial<ConsequenceInput> = {},
): ConsequenceInput => ({
  facts: { busy: false, report: r },
  inferences: { busy: false, report: r, requested: true },
  ...over,
});
const baseline = (blocking: number, commit = 7): ValidationBaseline => ({
  commit,
  conforms: blocking === 0,
  blocking,
  total: blocking,
  bySeverity: { violation: blocking, warning: 0, info: 0 },
  millis: 1,
});
const guard = (b: ValidationBaseline) =>
  ({ language: 'shacl', config: {}, status: { baseline: b } }) as unknown as WriteValidation;

describe('section states', () => {
  it('reads a complete preview as ready', () => {
    const c = consequencesOf(input(report()));
    expect(c.facts).toMatchObject({ state: 'ready', data: { total: 2, removalsComplete: true } });
    expect(c.facts.data!.added).toHaveLength(1);
    expect(c.inferences.state).toBe('ready');
    expect(tabCounts(c)).toMatchObject({ facts: 2, inferences: 1 });
  });

  it('gives no data and no count while loading, even over an older report', () => {
    const busy = { busy: true, report: report() };
    const c = consequencesOf({ facts: busy, inferences: { ...busy, requested: true } });
    for (const s of [c.facts, c.inferences, c.shapes, c.impact])
      expect(s).toMatchObject({ state: 'loading', data: null });
    expect(tabCounts(c)).toEqual({ facts: null, inferences: null, shapes: null });
  });

  it.each([
    [new ApiError(401, 'sign in'), 'unauthorized'],
    [new ApiError(403, 'no grant'), 'unauthorized'],
    [new ApiError(412, 'moved'), 'stale'],
    [new ApiError(409, 'moved', { code: 'head-moved' }), 'stale'],
    [new ApiError(501, 'built without reasoning'), 'unsupported'],
    [new ApiError(404, 'not found'), 'unsupported'],
    [new ApiError(404, 'no such branch', { code: 'no-such-branch' }), 'unavailable'],
    [new ApiError(422, 'budget', { code: 'reasoning-budget' }), 'unavailable'],
    [new TypeError('Failed to fetch'), 'unavailable'],
  ])('keeps %s apart from an empty result', (error, state) => {
    const read = { busy: false, report: null, failure: failureOf(error) };
    const c = consequencesOf({ facts: read, inferences: { ...read, requested: true } });
    for (const s of [c.facts, c.inferences, c.shapes, c.impact]) {
      expect(s).toMatchObject({ state, data: null });
      expect(s.message).toBeTruthy();
    }
  });

  it('marks every part stale once the target moved, and keeps what it read', () => {
    const c = consequencesOf(input(report({ validation: { status: 'passed', blocking: 0 } })), {
      moved: 'main is at commit 9 now.',
    });
    for (const s of [c.facts, c.inferences, c.shapes, c.impact]) {
      expect(s.state).toBe('stale');
      expect(s.message).toContain('commit 9');
    }
    expect(c.facts.data!.total).toBe(2);
    expect(tabCounts(c)).toEqual({ facts: null, inferences: null, shapes: null });
  });

  it('reads a failed precondition as stale, not as an empty write', () => {
    const c = consequencesOf(input(report({ outcome: 'precondition-failed', changes: undefined })));
    expect(c.facts).toMatchObject({ state: 'stale', data: null });
  });

  it('does not show inferences of another head beside the facts', () => {
    const c = consequencesOf(
      input(report(), {
        inferences: { busy: false, requested: true, report: report({ head: 8 }) },
      }),
    );
    expect(c.facts.state).toBe('ready');
    expect(c.inferences.state).toBe('stale');
  });

  it('counts the changes a capped list leaves out', () => {
    const c = consequencesOf(
      input(report({ changes: changes([quad('-', 'urn:x'), quad('-', 'urn:y')], 1500) })),
    );
    expect(c.facts.state).toBe('incomplete');
    expect(c.facts.message).toContain('2 of 1,500 changes');
    // the list ends among the removals, so more can follow
    expect(c.facts.data!.removalsComplete).toBe(false);
    expect(c.impact.data).toMatchObject({ removalsComplete: false });
  });

  it('reads a missing change list as unavailable, except of a write that changes nothing', () => {
    expect(consequencesOf(input(report({ changes: undefined }))).facts.state).toBe('unavailable');
    expect(
      consequencesOf(input(report({ changes: undefined, outcome: 'no-change' }))).facts,
    ).toMatchObject({ state: 'ready', data: { total: 0 } });
  });

  it('marks a preview with open conflicts incomplete', () => {
    const c = consequencesOf(input(report(), { provisional: 'Two conflicts have no choice.' }));
    expect(c.facts).toMatchObject({
      state: 'incomplete',
      message: 'Two conflicts have no choice.',
    });
    expect(c.inferences.state).toBe('incomplete');
  });
});

describe('inferences', () => {
  const state = (r: Partial<ConsequenceReport>) => consequencesOf(input(report(r))).inferences;

  it('separates not asked, not reported and refused', () => {
    const c = consequencesOf(
      input(report(), { inferences: { busy: false, report: null, requested: false } }),
    );
    expect(c.inferences).toMatchObject({ state: 'unavailable', data: null });
    expect(c.inferences.message).toContain('not been computed');
    expect(state({ entailments: undefined }).state).toBe('unsupported');
    expect(
      state({ entailments: null, entailmentsUnavailable: 'the merge gate refused the candidate' }),
    ).toMatchObject({
      state: 'unavailable',
      message: 'The merge gate refused the candidate.',
    });
  });

  it('gives exact counts for a capped sample and an unfinished check', () => {
    const s = state({ entailments: diff({ added: 240, removed: 3, sampleTruncated: true }) });
    expect(s.state).toBe('incomplete');
    expect(s.message).toContain('1 of 240 gained and 0 of 3 lost');
    expect(state({ entailments: diff({ findingsComplete: false }) })).toMatchObject({
      state: 'incomplete',
      message: 'The check for new inconsistencies did not finish.',
    });
  });
});

describe('shapes', () => {
  const shapes = (validation: GuardReport | undefined, v?: WriteValidation | null) =>
    consequencesOf(input(report({ validation })), { validation: v }).shapes;
  const results = (n: number) => Array.from({ length: n }, () => ({}));

  it('derives new and resolved results only when the counts settle them', () => {
    const r = (over: GuardReport): GuardReport => ({ status: 'warned', ...over });
    expect(shapeDelta(r({ blocking: 2 }), baseline(0))).toMatchObject({
      introduced: 2,
      resolved: 0,
      conforms: false,
    });
    expect(shapeDelta(r({ blocking: 0 }), baseline(3))).toMatchObject({
      introduced: 0,
      resolved: 3,
      conforms: true,
    });
    expect(shapeDelta(r({ blocking: 4, introduced: 2 }), baseline(5))).toMatchObject({
      introduced: 2,
      resolved: 3,
    });
    // three before and three after can be the same results or six different ones
    expect(shapeDelta(r({ blocking: 3 }), baseline(3))).toMatchObject({
      introduced: null,
      resolved: null,
    });
    expect(shapeDelta(r({ blocking: 1, introduced: 1 }), null).resolved).toBeNull();
  });

  it('keeps the results of a skipped write and claims nothing for a bypassed one', () => {
    expect(shapeDelta({ status: 'skipped', blocking: 0 }, baseline(2))).toMatchObject({
      before: 2,
      after: 2,
      introduced: 0,
      conforms: false,
    });
    expect(shapeDelta({ status: 'skipped', blocking: 0 }, null).conforms).toBeNull();
    expect(shapes({ status: 'bypassed', blocking: 0, total: 0 })).toMatchObject({
      state: 'unavailable',
    });
    expect(shapes({ status: 'passed', shapesError: 'bad shapes' })).toMatchObject({
      state: 'unavailable',
      message: 'SHACL could not run: Bad shapes.',
    });
  });

  it('ignores a baseline of another commit', () => {
    const v: GuardReport = { status: 'warned', blocking: 1, total: 1, results: results(1) };
    expect(shapes(v, guard(baseline(0)))).toMatchObject({ state: 'ready' });
    const old = shapes(v, guard(baseline(0, 6)));
    expect(old.state).toBe('incomplete');
    expect(old.data![0].before).toBeNull();
  });

  it('counts the results a capped report leaves out', () => {
    const s = shapes(
      { status: 'rejected', blocking: 250, total: 250, truncated: true, results: results(100) },
      guard(baseline(0)),
    );
    expect(s).toMatchObject({ state: 'incomplete', message: 'SHACL lists 100 of 250 results.' });
    // ShEx counts its conforming associations in the total
    expect(
      shapes({ language: 'shex', status: 'passed', blocking: 0, total: 40, results: [] }, null)
        .message,
    ).not.toContain('of 40');
  });

  it('reads each language of a combined guard', () => {
    const s = shapes({
      status: 'rejected',
      blocking: 1,
      total: 5,
      guards: [
        { language: 'shacl', status: 'passed', blocking: 0, total: 0, results: [] },
        { language: 'shex', status: 'rejected', blocking: 1, total: 5, results: results(1) },
      ],
    });
    expect(s.data!.map((d) => [d.report.language, d.conforms])).toEqual([
      ['shacl', true],
      ['shex', false],
    ]);
  });

  it('does not call an unguarded target conforming', () => {
    expect(shapes(undefined, null)).toMatchObject({ state: 'unavailable', data: null });
    expect(shapes(undefined, null).message).toContain('no write-time validation');
    expect(shapes(undefined).message).toContain('unchecked');
  });
});

describe('heads', () => {
  const heads = [{ branch: 'main', seq: 7 }];
  it('reports a later head and a missing branch, and trusts an older list', () => {
    expect(movedHeads([{ name: 'main', head: 7 }], heads)).toBeNull();
    expect(movedHeads([{ name: 'main', head: 6 }], heads)).toBeNull();
    expect(movedHeads([{ name: 'main', head: 9 }], heads)).toContain('commit 9 now');
    expect(movedHeads([], heads)).toContain('no longer exists');
  });
});

describe('exact values', () => {
  it('keeps statements as the server wrote them and refuses terms it cannot keep', () => {
    const q: DiffQuad = {
      op: '-',
      subject: '_:b0',
      predicate: '<urn:p>',
      object: '"a\\"b\\n"@en-GB',
      graph: '<urn:g>',
    };
    expect(statementOf(q)).toBe('_:b0 <urn:p> "a\\"b\\n"@en-GB <urn:g> .');
    expect(removedFact(q)).toEqual({
      triple: [
        { type: 'bnode', value: 'b0' },
        uri('urn:p'),
        { type: 'literal', value: 'a"b\n', 'xml:lang': 'en-GB' },
      ],
      graph: uri('urn:g'),
      role: 'assertion',
    });
    expect(exactTerm('"01"^^<urn:dt>')).toEqual({
      type: 'literal',
      value: '01',
      datatype: 'urn:dt',
    });
    expect(exactTerm('<<( <urn:a> <urn:p> <urn:b> )>>')).toBeNull();
    expect(exactTerm('"x"@ar--rtl')).toBeNull();
    expect(exactTerm('"\\U0001F600"')).toBeNull();
  });
});

describe('proofs', () => {
  const type = (s: string, c: string) => ({ s: uri(s), p: uri(RDF_TYPE), o: uri(c) });
  const tree: Derivation = {
    id: 1,
    triple: type('urn:a', 'urn:D'),
    kind: 'derived',
    depth: 1,
    premises: [
      { id: 2, triple: type('urn:a', 'urn:C'), kind: 'asserted', depth: 0 },
      {
        id: 3,
        triple: { s: uri('urn:C'), p: uri(SUBCLASS), o: uri('urn:D') },
        kind: 'asserted',
        depth: 0,
        missing: true,
      },
    ],
  };
  const answer: WhyNotExplanation = {
    mode: 'whyNot',
    entailed: false,
    commit: 7,
    hypotheses: [{ missing: [tree.premises![1].triple], placeholders: [], tree }],
  };
  const facts = (added: DiffQuad[], removed: DiffQuad[] = [], removalsComplete = true): Facts => ({
    added,
    removed,
    total: added.length + removed.length,
    removalsComplete,
  });
  const axiom = quad('+', 'urn:C', SUBCLASS, '<urn:D>');

  it('proves a gained inference only from facts the write adds and keeps', () => {
    expect(candidateDerivation(answer, facts([axiom]))).toEqual({ tree, uses: [axiom] });
    expect(candidateDerivation(answer, facts([quad('+', 'urn:z')]))).toBeNull();
    expect(
      candidateDerivation(answer, facts([axiom], [quad('-', 'urn:a', RDF_TYPE, '<urn:C>')])),
    ).toBeNull();
    // a removal that is not listed or not readable could be a premise
    expect(candidateDerivation(answer, facts([axiom], [], false))).toBeNull();
    expect(
      candidateDerivation(answer, facts([axiom], [quad('-', 'urn:a', 'urn:p', '<<( … )>>')])),
    ).toBeNull();
    const open = { ...answer.hypotheses![0], placeholders: ['_:x'] };
    expect(candidateDerivation({ ...answer, hypotheses: [open] }, facts([axiom]))).toBeNull();
  });

  it('reads supports of an unsatisfiable class where a commit entails it', () => {
    const nothing = uri('http://www.w3.org/2002/07/owl#Nothing');
    const row: [Term, Term, Term] = [uri('urn:C'), uri(SUBCLASS), nothing];
    const dev = { ds: 'x@dev', commit: 3, notice: '' };
    expect(proofOf(row, 'lost', dev)).toEqual({ kind: 'class', classIri: 'urn:C', state: null });
    expect(proofOf(row, 'gained', dev)).toMatchObject({ kind: 'class', state: dev });
    expect(proofOf(row, 'gained', null).kind).toBe('candidate');
    expect(proofOf([row[0], row[1], uri('urn:D')], 'lost', dev).kind).toBe('before');
  });
});

describe('ConsequenceDrawer (SSR)', () => {
  const drawer = (i: ConsequenceInput, tab: 'facts' | 'inferences' | 'shapes' | 'impact') =>
    render(ConsequenceDrawer, {
      props: {
        ds: 'uni@dev',
        subject: 'An edit',
        input: i,
        heads: [],
        prefixes: {},
        tab,
        canWrite: true,
        oncompute: () => {},
        onrefresh: () => {},
        onclose: () => {},
      },
    }).body;

  it('labels a non-modal dialog with four tabs', () => {
    const body = drawer(input(report()), 'facts');
    expect(body).toMatch(/role="dialog"/);
    expect(body).not.toContain('aria-modal');
    expect(body.match(/role="tab"/g)).toHaveLength(4);
    expect(body).toMatch(/uni@dev at commit\s+7/);
    expect(body).toContain('&lt;urn:a> &lt;urn:p> &lt;urn:o> .');
  });

  it('makes each inference a proof button', () => {
    const body = drawer(input(report()), 'inferences');
    expect(body).toMatch(/<button[^>]*class="proof/);
  });

  it('never says that a failed read changes nothing', () => {
    const read = {
      busy: false,
      report: null,
      failure: failureOf(new ApiError(503, 'overloaded')),
    };
    for (const tab of ['facts', 'inferences', 'shapes', 'impact'] as const) {
      const body = drawer({ facts: read, inferences: { ...read, requested: true } }, tab);
      expect(body).toContain('data-state="unavailable"');
      expect(body).toContain('Overloaded.');
      expect(body).not.toMatch(/changes no facts|removes no facts|None/);
    }
  });

  it('says that stored answers are unknown, and lists gate checks and removals', () => {
    const body = drawer(
      input(report(), {
        gate: {
          passed: false,
          source: { branch: 'dev', branchId: 'a', seq: 1 },
          target: { branch: 'main', branchId: 'b', seq: 7 },
          suites: [{ suite: 'urn:suite', passed: false, blocked: ['urn:check'] }],
        },
      }),
      'impact',
    );
    expect(body).toContain('data-state="unsupported"');
    expect(body).toContain('changed answers are unknown');
    expect(body).toContain('1 blocking: urn:check');
    expect(body).toContain('Preview removing &lt;urn:x>');
  });
});
