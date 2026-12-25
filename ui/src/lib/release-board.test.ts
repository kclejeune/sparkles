import { describe, expect, it } from 'vitest';
import {
  ApiError,
  type MergeOutcome,
  type SparklesResult,
  type StoredQuery,
  type Term,
} from './api';
import { sha256 } from './sha256';
import type { GateCheckResult, GateSuiteVerdict } from './merge-gate';
import {
  audienceOf,
  basisOf,
  buildGroups,
  candidateProblem,
  checksQuery,
  compareAnswers,
  comparePins,
  countCells,
  definitionProblem,
  evidenceTerms,
  failureOf,
  gatesComplete,
  membershipQuery,
  ofHeads,
  parseChecks,
  parseProposal,
  pinProblem,
  proposalIds,
  readProposals,
  staleReasons,
  type RequiredSuite,
  type SuiteCheck,
} from './release-board';

const u = (value: string): Term => ({ type: 'uri', value });
const lit = (value: string): Term => ({ type: 'literal', value });
const bn = (value: string): Term => ({ type: 'bnode', value });

const preview = (over: Partial<MergeOutcome> = {}): MergeOutcome => ({
  upToDate: false,
  fastForward: true,
  source: { branch: 'dev', seq: 7 },
  target: { branch: 'main', seq: 4 },
  base: { branch: 'main', seq: 4 },
  conflicts: { found: 0, resolved: 0 },
  ...over,
});

const stored = (name: string, over: Partial<StoredQuery> = {}): StoredQuery => ({
  name,
  kind: 'SELECT',
  mcp: false,
  version: { version: 1, created: '2026-01-01T00:00:00Z', digest: `d-${name}` },
  ...over,
});

const check = (id: string, name?: string, version = 1): SuiteCheck => ({
  suite: 'urn:s',
  check: id,
  type: name ? 'QueryCheck' : 'ShaclCheck',
  query: name ? { name, version } : undefined,
});

const result = (id: string, over: Partial<GateCheckResult> = {}): GateCheckResult => ({
  check: id,
  status: 'passed',
  blocks: false,
  ...over,
});

const verdict = (
  results: GateCheckResult[],
  over: Partial<GateSuiteVerdict> = {},
): MergeOutcome['gate'] => {
  const blocked = results.filter((r) => r.blocks && r.status === 'failed').map((r) => r.check);
  const suite = {
    suite: 'urn:s',
    passed: !blocked.length,
    blocked,
    report: { results },
    ...over,
  };
  return {
    passed: suite.passed,
    source: { branch: 'dev', branchId: 'b', seq: 7 },
    target: { branch: 'main', branchId: 'a', seq: 4 },
    suites: [suite],
  };
};

const required: RequiredSuite[] = [{ suite: 'urn:s', revision: 'r', state: 'current' }];

const answer = (vars: string[], rows: (Term | null)[][], total = rows.length) =>
  ({
    queryType: 'SELECT',
    vars,
    rows,
    meta: { totalRows: total, sentRows: rows.length },
  }) as unknown as SparklesResult;

describe('failureOf', () => {
  it('sorts refusals from missing routes and other failures', () => {
    expect(failureOf(new ApiError(401, 'x')).state).toBe('unauthorized');
    expect(failureOf(new ApiError(403, 'x')).state).toBe('unauthorized');
    expect(failureOf(new ApiError(501, 'x')).state).toBe('unsupported');
    expect(failureOf(new ApiError(500, 'x')).state).toBe('unavailable');
    expect(failureOf(new Error('x')).state).toBe('unavailable');
  });
  it('reads a 404 as a missing route only when the data is known to exist', () => {
    expect(failureOf(new ApiError(404, 'x')).state).toBe('unavailable');
    expect(failureOf(new ApiError(404, 'x'), true).state).toBe('unsupported');
    expect(failureOf(new ApiError(404, 'x', { code: 'no-such-branch' }), true).state).toBe(
      'unavailable',
    );
  });
});

describe('the checks of the suites', () => {
  it('escapes the suite IRIs it puts in the query', () => {
    expect(checksQuery(['urn:a> } DROP'])).not.toContain('urn:a> }');
  });
  it('knows an answer is ungated only when every check was read', () => {
    const checks = [check('urn:c1', 'q1')];
    const judged = (...ids: string[]) => verdict(ids.map((id) => result(id)))!.suites;
    expect(gatesComplete(required, checks, judged('urn:c1'))).toBe(true);
    expect(gatesComplete([], [], [])).toBe(true);
    // refused or cut reads, a hidden suite graph and a hidden check
    expect(gatesComplete(null, checks, [])).toBe(false);
    expect(gatesComplete(required, null, [])).toBe(false);
    expect(gatesComplete(required, [], [])).toBe(false);
    expect(gatesComplete(required, checks, judged('urn:c1', 'urn:c2'))).toBe(false);
  });
  it('keeps one row per check and the version a check pins', () => {
    const row = {
      suite: u('urn:s'),
      check: u('urn:c'),
      type: u('urn:x-sparkles:checks#QueryCheck'),
      name: lit('q'),
      version: lit('3'),
      digest: lit('sha256:x'),
    };
    expect(parseChecks([row, { ...row, label: lit('again') }, { suite: u('urn:s') }])).toEqual([
      {
        suite: 'urn:s',
        check: 'urn:c',
        type: 'QueryCheck',
        label: undefined,
        query: { name: 'q', version: 3, digest: 'sha256:x' },
      },
    ]);
  });
  it('reads the type of the checks vocabulary whichever type comes first', () => {
    const row = { suite: u('urn:s'), check: u('urn:c'), name: lit('q'), version: lit('3') };
    const own = { ...row, type: u('urn:x-sparkles:checks#QueryCheck') };
    const other = { ...row, type: u('urn:example:Rule') };
    for (const rows of [
      [own, other],
      [other, own],
    ])
      expect(parseChecks(rows)).toMatchObject([
        { check: 'urn:c', type: 'QueryCheck', query: { name: 'q', version: 3 } },
      ]);
    expect(parseChecks([other])).toEqual([]);
    expect(checksQuery(['urn:s'])).toContain(
      'FILTER(STRSTARTS(STR(?type), "urn:x-sparkles:checks#"))',
    );
  });
});

describe('buildGroups', () => {
  const build = (over: Partial<Parameters<typeof buildGroups>[0]> = {}) =>
    buildGroups({
      preview: preview({ gate: verdict([result('urn:c1'), result('urn:c2')]) }),
      required,
      checks: [check('urn:c1', 'q1'), check('urn:c2')],
      queries: [stored('q1'), stored('q2')],
      ...over,
    });

  it('groups the answers by suite and lists the others last', () => {
    const [gate, free] = build();
    expect(gate.suite).toBe('urn:s');
    expect(gate.cells.map((c) => [c.title, c.status])).toEqual([['q1', 'pending']]);
    expect(gate).toMatchObject({ otherChecks: 1, unlistedChecks: 0 });
    expect(free.suite).toBeNull();
    expect(free.cells.map((c) => c.title)).toEqual(['q2']);
  });

  it('shows a blocked answer and still compares it for the evidence', () => {
    const [gate] = build({
      preview: preview({
        gate: verdict([
          result('urn:c1', {
            status: 'failed',
            blocks: true,
            messages: ['returned 2 solutions'],
          }),
        ]),
      }),
    });
    expect(gate.cells[0]).toMatchObject({
      status: 'blocked',
      reason: 'returned 2 solutions',
      judged: true,
      read: { name: 'q1', version: 1 },
    });
  });

  it('gives a check that blocks without an answer its own row', () => {
    const [gate] = build({
      preview: preview({
        gate: verdict([result('urn:c1'), result('urn:c2', { status: 'failed', blocks: true })]),
      }),
    });
    expect(gate.cells.map((c) => [c.title, c.status])).toEqual([
      ['q1', 'pending'],
      ['urn:c2', 'blocked'],
    ]);
  });

  it('keeps a blocking check whose suite graph could not be read', () => {
    const [gate] = build({
      checks: [],
      preview: preview({
        gate: verdict([result('urn:c9', { status: 'failed', blocks: true })]),
      }),
    });
    expect(gate.cells.map((c) => [c.title, c.status])).toEqual([['urn:c9', 'blocked']]);
  });

  it('does not say what a check pins when only the verdict names it', () => {
    const [gate] = build({ checks: [check('urn:c1', 'q1')] });
    expect(gate).toMatchObject({ otherChecks: 0, unlistedChecks: 1 });
    const [none] = build({ checks: [] });
    expect(none).toMatchObject({ otherChecks: 0, unlistedChecks: 2, cells: [] });
  });

  it('never clears an answer that the gate did not judge', () => {
    const [unjudged] = build({
      preview: preview({
        gate: verdict([], {
          passed: false,
          error: 'suite-invalid',
          report: undefined,
        }),
      }),
    });
    expect(unjudged.cells[0].status).toBe('unavailable');
    expect(unjudged.cells[0].reason).toContain('suite-invalid');
    const [silent] = build({ preview: preview() });
    expect(silent.cells[0]).toMatchObject({
      status: 'unavailable',
      judged: true,
    });
    const [timedOut] = build({
      preview: preview({
        gate: verdict([
          result('urn:c1', {
            status: 'error',
            blocks: true,
            code: 'check-timeout',
          }),
        ]),
      }),
    });
    expect(timedOut.cells[0].status).toBe('unavailable');
  });

  it('does not compare answers when the source is not the merged candidate', () => {
    const diverged = preview({
      fastForward: false,
      gate: verdict([result('urn:c1')]),
    });
    expect(candidateProblem(diverged)).toContain('Merge main into dev');
    for (const g of build({ preview: diverged }))
      for (const c of g.cells) {
        expect(c.status).toBe('unavailable');
        expect(c.read).toBeUndefined();
      }
    const conflicted = preview({ fastForward: false, conflictCount: 2 });
    expect(candidateProblem(conflicted)).toContain('open conflicts');
  });

  it('reads an up-to-date target as unchanged, without a verdict', () => {
    const cells = build({ preview: preview({ upToDate: true }) }).flatMap((g) => g.cells);
    // the pinned definition is looked up first, since it may be gone
    expect(cells.map((c) => c.status)).toEqual(['pending', 'unchanged']);
  });

  it('never shows a pinned answer without its definition as unchanged', () => {
    const upToDate = preview({ upToDate: true });
    for (const queries of [null, [], [stored('q1', { visibility: 'private', owner: 'user:b' })]]) {
      const [gate] = build({ preview: upToDate, queries });
      expect(gate.cells[0]).toMatchObject({ status: 'unavailable', read: undefined });
    }
  });

  it('does not judge a pinned version by the latest one', () => {
    const [gate] = build({
      queries: [stored('q1', { kind: 'UPDATE', parameters: { a: { type: 'iri' } } })],
    });
    expect(gate.cells[0]).toMatchObject({ status: 'pending', read: { name: 'q1' } });
  });

  it('checks a pinned definition by the digest of its text', () => {
    const text = 'SELECT * { ?s ?p ?o }';
    const read = { name: 'q1', version: 1, pin: { textDigest: `sha256:${sha256(text)}` } };
    expect(pinProblem(read, stored('q1', { query: text }))).toBeNull();
    // the query was deleted and another one stored under its name
    expect(pinProblem(read, stored('q1', { query: 'ASK {}' }))?.reason).toContain(
      'not the query the suite pinned',
    );
    expect(pinProblem({ ...read, version: 2 }, stored('q1', { query: text }))?.status).toBe(
      'unavailable',
    );
    expect(pinProblem({ ...read, pin: {} }, stored('q1', { query: text }))?.reason).toContain(
      'does not pin the text',
    );
    const parameters = { a: { type: 'integer', default: 1 } } as StoredQuery['parameters'];
    expect(pinProblem(read, stored('q1', { query: text, parameters }))?.status).toBe('unsupported');
  });

  it('marks updates and queries that need values as unsupported', () => {
    expect(definitionProblem({ kind: 'UPDATE' })).toContain('no answer');
    expect(definitionProblem({ kind: 'SELECT', parameters: { a: { type: 'iri' } } })).toContain(
      'value for a',
    );
    expect(
      definitionProblem({
        kind: 'SELECT',
        parameters: { a: { type: 'integer', default: 1 } },
      }),
    ).toBeNull();
    const [, free] = build({
      queries: [stored('q1'), stored('q2', { kind: 'UPDATE' })],
    });
    expect(free.cells[0]).toMatchObject({
      status: 'unsupported',
      read: undefined,
    });
  });

  it('reads the pinned version and names the latest one', () => {
    const [gate] = build({
      checks: [check('urn:c1', 'q1', 2)],
      queries: [stored('q1', { version: { version: 5, created: '', digest: 'x' } })],
    });
    expect(gate.cells[0]).toMatchObject({
      read: { version: 2 },
      currentVersion: 5,
    });
    expect(gate.cells[0].read?.digest).toBeUndefined();
  });

  it('keeps a private query apart from the shared one a suite pins', () => {
    const groups = build({
      queries: [stored('q1'), stored('q1', { visibility: 'private', owner: 'user:bob' })],
    });
    expect(groups[0].cells[0].audience).toBe('Dataset readers');
    expect(groups[0].cells[0].read?.owner).toBeUndefined();
    expect(groups[1].cells[0].audience).toBe('Private to user:bob');
    expect(groups[1].cells[0].read?.owner).toBe('user:bob');
    expect(audienceOf(undefined)).toBe('Unknown');
  });

  it('counts every state', () => {
    expect(countCells(build())).toMatchObject({ open: 2, blocked: 0 });
  });
});

describe('compareAnswers', () => {
  it('compares rows as bags and keeps only the changed ones', () => {
    const before = answer(['a'], [[u('urn:1')], [u('urn:2')], [u('urn:2')]]);
    expect(
      compareAnswers(before, answer(['a'], [[u('urn:2')], [u('urn:1')], [u('urn:2')]])).status,
    ).toBe('unchanged');
    const c = compareAnswers(before, answer(['a'], [[u('urn:1')], [u('urn:2')], [u('urn:3')]]));
    expect(c.status).toBe('changed');
    expect(c.changes).toMatchObject({ added: 1, removed: 1, unchanged: 2 });
    expect(c.changes?.marks).toEqual(['added', 'removed']);
  });

  it('compares ASK answers', () => {
    const ask = (boolean: boolean) =>
      ({ queryType: 'ASK', boolean, meta: {} }) as unknown as SparklesResult;
    expect(compareAnswers(ask(true), ask(true)).status).toBe('unchanged');
    expect(compareAnswers(ask(true), ask(false))).toMatchObject({
      status: 'changed',
      reason: 'The answer goes from true to false.',
    });
  });

  it('does not call a relabelled blank node a change', () => {
    const row = (b: string, v: string) => [bn(b), lit(v)];
    const a = answer(['b', 'v'], [row('x', '1')]);
    expect(compareAnswers(a, answer(['b', 'v'], [row('y', '1')])).status).toBe('unsupported');
    expect(compareAnswers(a, answer(['b', 'v'], [row('y', '2')])).status).toBe('changed');
  });

  it('claims nothing from a prefix unless the totals differ', () => {
    const cut = (total: number) => answer(['a'], [[u('urn:1')]], total);
    expect(compareAnswers(cut(9), cut(9)).status).toBe('unavailable');
    const c = compareAnswers(cut(9), cut(8));
    expect(c.status).toBe('changed');
    expect(c.changes).toBeUndefined();
  });
});

describe('partial answers', () => {
  it('takes no total from a DESCRIBE that the server cut', () => {
    const describe = (n: number, cut: boolean) =>
      ({
        queryType: 'DESCRIBE',
        triples: Array.from({ length: n }, (_, i) => [u(`urn:${i}`), u('urn:p'), u('urn:o')]),
        meta: { totalRows: n, sentRows: n, describeTruncated: cut },
      }) as unknown as SparklesResult;
    expect(compareAnswers(describe(3, false), describe(2, true)).status).toBe('unavailable');
    expect(compareAnswers(describe(3, true), describe(2, true)).status).toBe('unavailable');
    expect(compareAnswers(describe(3, false), describe(2, false)).status).toBe('changed');
  });

  it('says when a result is of the branch heads', () => {
    expect(ofHeads({ status: 'unchanged', reason: 'Same.' }).reason).toContain('branch heads');
    expect(ofHeads({ status: 'unavailable', reason: 'No.' }).reason).toBe('No.');
  });
});

describe('evidenceTerms', () => {
  it('names the IRIs of a row, or its literals when it has none', () => {
    expect(evidenceTerms([u('urn:a'), lit('x'), u('urn:a'), bn('b'), null])).toEqual(['<urn:a>']);
    expect(evidenceTerms([lit('x'), bn('b')])).toEqual(['"x"']);
    expect(evidenceTerms([bn('b'), null])).toEqual([]);
  });
});

describe('staleReasons', () => {
  const branches = [
    { name: 'main', id: 'a', head: 4 },
    { name: 'dev', id: 'b', head: 7 },
  ];
  const basis = basisOf(preview(), branches, required, [stored('q')]);
  const now = { branches, suites: required, queries: [stored('q')] };

  it('is empty while nothing moved', () => {
    expect(staleReasons(basis, now)).toEqual([]);
  });
  it('names a moved, replaced or deleted branch', () => {
    const [main, dev] = branches;
    expect(staleReasons(basis, { ...now, branches: [main, { ...dev, head: 8 }] })).toEqual([
      'dev moved from commit 7 to 8.',
    ]);
    expect(staleReasons(basis, { ...now, branches: [main, { ...dev, id: 'c' }] })).toEqual([
      'dev is now another branch.',
    ]);
    expect(staleReasons(basis, { ...now, branches: [main] })).toEqual(['The branch dev is gone.']);
  });
  it('names changed suites and queries', () => {
    expect(
      staleReasons(basis, {
        ...now,
        suites: [],
        queries: [stored('q'), stored('r')],
      }),
    ).toEqual(['The required gate suites changed.', 'The stored queries changed.']);
  });
});

const sha = (c: string) => c.repeat(64);
const pin = (resource: string, version: string, c: string) => ({
  pin: { resource, version },
  sha256: sha(c),
});
const lock = (root: ReturnType<typeof pin>, ...imports: ReturnType<typeof pin>[]) => ({
  kind: 'import-lock',
  format: 1,
  root,
  imports,
});
const proposal = {
  kind: 'vocabulary-lock-proposal',
  format: 1,
  base: lock(pin('voc', '1', 'a'), pin('same', '1', 'b'), pin('gone', '1', 'c')),
  proposed: lock(pin('voc', '2', 'd'), pin('same', '1', 'b'), pin('new', '1', 'e')),
  added: [],
  removed: [],
  gates: { lockVerified: true, termsAccepted: false, redistribution: 'warn' },
};

describe('lock proposals', () => {
  it('compares the pins with the upgraded vocabulary first', () => {
    const p = parseProposal('urn:p', JSON.stringify(proposal))!;
    expect(comparePins(p.base, p.proposed).map((x) => [x.resource, x.change])).toEqual([
      ['voc', 'version'],
      ['gone', 'removed'],
      ['new', 'added'],
      ['same', 'same'],
    ]);
    expect(
      comparePins(p.base, { ...p.base, root: pin('voc', '1', 'f') }).find((x) => x.root)?.change,
    ).toBe('content');
  });

  it('refuses a document it does not know', () => {
    expect(parseProposal('urn:p', '{')).toBeNull();
    expect(parseProposal('urn:p', JSON.stringify({ ...proposal, format: 2 }))).toBeNull();
    const bad = {
      ...proposal,
      base: lock({ ...pin('voc', '1', 'a'), sha256: 'no' }),
    };
    expect(parseProposal('urn:p', JSON.stringify(bad))).toBeNull();
  });

  it('leaves out what the target has and counts what it cannot read', () => {
    const row = (id: string, doc: unknown) => ({
      id: u(id),
      doc: lit(JSON.stringify(doc)),
    });
    const read = readProposals(
      [row('urn:1', proposal), row('urn:2', proposal), row('urn:3', { format: 9 })],
      [row('urn:1', proposal)],
    );
    expect(read.proposals.map((p) => p.id)).toEqual(['urn:2']);
    expect(read).toMatchObject({
      onTarget: 1,
      unreadable: 1,
      truncated: false,
    });
  });

  it('asks the target for the listed proposals and says when more are recorded', () => {
    const rows = Array.from({ length: 51 }, (_, i) => ({ id: u(`urn:${i}`), doc: lit('{}') }));
    const ids = proposalIds(rows);
    expect(ids).toHaveLength(50);
    expect(membershipQuery(ids)).toContain('<urn:49>');
    expect(membershipQuery(ids)).not.toContain('<urn:50>');
    // all that were read are on the target, but the last was not read
    expect(readProposals(rows, rows.slice(0, 50))).toMatchObject({
      proposals: [],
      onTarget: 50,
      truncated: true,
    });
    expect(readProposals(rows.slice(0, 2), []).truncated).toBe(false);
    expect(readProposals([{ id: bn('b'), doc: lit('{}') }], []).unreadable).toBe(1);
  });
});
