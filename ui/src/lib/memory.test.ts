import { describe, expect, it } from 'vitest';
import type { RecallCitation, RecallFact } from './ask-api';
import {
  ACTIVITY_QUERY,
  AGENTS_QUERY,
  conflictsOf,
  confidence,
  uncertainChange,
  factChanges,
  fateLine,
  filterChoices,
  filterFacts,
  graphPrefixes,
  groupByPredicate,
  historyOf,
  isReviewBranch,
  principalName,
  SOURCES_QUERY,
  LISTING_LIMIT,
  listed,
} from './memory';

const facts: RecallFact[] = [
  { s: 'ex:ana', p: 'org:memberOf', o: 'res:payments', citation: 1, status: 'unreviewed' },
  { s: 'ex:ana', p: 'schema:email', o: '"ana@example.org"', citation: 2, status: 'reviewed' },
  { s: 'ex:ana', p: 'ex:worksOn', o: 'res:proj-17', citation: 1 },
  { s: 'ex:ana', p: 'ex:worksOn', o: 'res:proj-17', citation: 3 },
  { s: 'ex:ana', p: 'org:memberOf', o: 'res:payments', citation: 2, status: 'reviewed' },
];
const citations: RecallCitation[] = [
  { id: 1, graph: 'https://example.org/notes/2026-10-08', by: 'urn:x-sparkles:principal:agent-7' },
  { id: 2, graph: 'https://example.org/hr' },
  { id: 3, graph: 'https://example.org/notes/2026-10-01', by: 'urn:x-sparkles:principal:agent-9' },
];
const none = { graphs: new Set<string>(), agents: new Set<string>() };

describe('groupByPredicate', () => {
  it('groups values by predicate and merges their citations', () => {
    expect(groupByPredicate(facts, 'ex:ana')).toEqual([
      {
        p: 'org:memberOf',
        incoming: false,
        values: [{ s: 'ex:ana', o: 'res:payments', citations: [1, 2], status: 'reviewed' }],
      },
      {
        p: 'schema:email',
        incoming: false,
        values: [{ s: 'ex:ana', o: '"ana@example.org"', citations: [2], status: 'reviewed' }],
      },
      {
        p: 'ex:worksOn',
        incoming: false,
        values: [{ s: 'ex:ana', o: 'res:proj-17', citations: [1, 3], status: undefined }],
      },
    ]);
  });
});

describe('facts that point at the entity', () => {
  const lead = (s: string, citation: number): RecallFact => ({
    s,
    p: 'ex:manages',
    o: 'ex:ana',
    citation,
  });
  const own: RecallFact = { s: 'ex:ana', p: 'ex:manages', o: 'ex:kai', citation: 3 };

  it('keep their subjects apart from each other and from the entity', () => {
    const groups = groupByPredicate([lead('ex:bo', 1), own, lead('ex:cy', 2)], 'ex:ana');
    expect(groups.map((g) => [g.incoming, g.values.map((v) => [v.s, v.o, v.citations])])).toEqual([
      [
        true,
        [
          ['ex:bo', 'ex:ana', [1]],
          ['ex:cy', 'ex:ana', [2]],
        ],
      ],
      [false, [['ex:ana', 'ex:kai', [3]]]],
    ]);
  });

  it('change one subject at a time', () => {
    const changes = factChanges(
      [lead('ex:bo', 1), lead('ex:cy', 2)],
      [lead('ex:cy', 2), lead('ex:di', 4)],
      'ex:ana',
    );
    // another subject's fact does not replace the one that is gone
    expect(changes.map((c) => [c.kind, c.s])).toEqual([
      ['added', 'ex:di'],
      ['retracted', 'ex:bo'],
    ]);
  });
});

describe('filters', () => {
  it('offers the graphs and agents of the citations', () => {
    expect(filterChoices({ citations })).toEqual({
      graphs: [
        'https://example.org/hr',
        'https://example.org/notes/2026-10-01',
        'https://example.org/notes/2026-10-08',
      ],
      agents: ['urn:x-sparkles:principal:agent-7', 'urn:x-sparkles:principal:agent-9'],
    });
  });

  it('keeps the facts whose citation passes', () => {
    expect(filterFacts(facts, citations, none)).toBe(facts);
    const hr = filterFacts(facts, citations, {
      graphs: new Set(['https://example.org/hr']),
      agents: new Set(),
    });
    expect(hr.map((f) => f.citation)).toEqual([2, 2]);
    const agent = filterFacts(facts, citations, {
      graphs: new Set(),
      agents: new Set(['urn:x-sparkles:principal:agent-9']),
    });
    expect(agent.map((f) => f.citation)).toEqual([3]);
  });

  it('lists the history of a subject, newest invalidation first', () => {
    const h = [
      {
        s: 'ex:ana',
        p: 'org:memberOf',
        o: 'ex:platform',
        graph: 'g1',
        reifier: 'r1',
        invalidatedAt: '2026-10-08T09:14:03Z',
      },
      { s: 'ex:kai', p: 'p', o: 'o', graph: 'g1', reifier: 'r2' },
      {
        s: 'ex:ana',
        p: 'ex:due',
        o: '"x"',
        graph: 'g2',
        reifier: 'r3',
        invalidatedAt: '2026-10-09T00:00:00Z',
      },
    ];
    expect(historyOf(h, 'ex:ana', none).map((x) => x.reifier)).toEqual(['r3', 'r1']);
    expect(
      historyOf(h, 'ex:ana', { graphs: new Set(['g1']), agents: new Set() }).map((x) => x.reifier),
    ).toEqual(['r1']);
    expect(historyOf(undefined, 'ex:ana', none)).toEqual([]);
  });

  it('says what became of a fact', () => {
    const h = {
      s: 'ex:ana',
      p: 'org:memberOf',
      o: 'ex:platform',
      graph: 'g1',
      reifier: '<urn:uuid:r1>',
      invalidatedAt: '2026-10-08T09:14:03Z',
    };
    expect(fateLine({ ...h, replacedBy: '<urn:uuid:r2>' }, 3)).toBe(
      'superseded on 2026-10-08 by [3]',
    );
    expect(fateLine({ ...h, replacedBy: '<urn:uuid:r2>' })).toBe(
      'superseded on 2026-10-08 by <urn:uuid:r2>',
    );
    expect(fateLine(h)).toBe('retracted on 2026-10-08');
    expect(fateLine({ ...h, invalidatedAt: undefined })).toBe('retracted');
  });

  it('finds the conflicts of a subject', () => {
    const c = [
      { s: 'ex:ana', p: 'ex:startDate', values: [] },
      { s: 'ex:kai', p: 'ex:startDate', values: [] },
    ];
    expect(conflictsOf(c, 'ex:ana')).toHaveLength(1);
  });
});

describe('names', () => {
  it('shortens principals', () => {
    expect(principalName('urn:x-sparkles:principal:agent-7')).toBe('agent-7');
    expect(principalName('<urn:x-sparkles:principal:agent-7>')).toBe('agent-7');
    expect(principalName('ex:someone')).toBe('ex:someone');
  });

  it('reduces graphs to their prefixes', () => {
    expect(
      graphPrefixes([
        'https://example.org/memory/agents/agent-7/s1',
        'https://example.org/memory/agents/agent-7/s2',
        'https://example.org/notes/2026-10-08',
      ]),
    ).toEqual(['https://example.org/memory/agents/agent-7/', 'https://example.org/notes/']);
  });

  it('knows review branches', () => {
    expect(isReviewBranch('proposals/agent-7/inbox')).toBe(true);
    expect(isReviewBranch('proposals.agent-7.inbox')).toBe(true);
    expect(isReviewBranch('ingest.standup-1')).toBe(true);
    expect(isReviewBranch('proposalsx')).toBe(false);
    expect(isReviewBranch('ingest/standup-1')).toBe(true);
    expect(isReviewBranch('review/x')).toBe(true);
    expect(isReviewBranch('scratch-s2')).toBe(true);
    expect(isReviewBranch('main')).toBe(false);
    expect(isReviewBranch('dev')).toBe(false);
  });
});

describe('the Memory page queries', () => {
  it('are bounded', () => {
    for (const q of [AGENTS_QUERY, SOURCES_QUERY, ACTIVITY_QUERY])
      expect(q).toMatch(/\bLIMIT \d+$/);
    expect(ACTIVITY_QUERY).toMatch(/LIMIT 20$/);
  });
});

describe('factChanges', () => {
  const fact = (p: string, o: string, citation: number | string = 1): RecallFact => ({
    s: 'ex:ana',
    p,
    o,
    citation,
  });

  it('lists added, superseded and retracted facts', () => {
    const before = [
      fact('org:memberOf', 'res:platform'),
      fact('schema:email', '"ana@example.org"'),
      fact('ex:nickname', '"A"'),
    ];
    const after = [
      fact('org:memberOf', 'res:payments', 2),
      fact('schema:email', '"ana@example.org"'),
    ];
    expect(factChanges(before, after, 'ex:ana')).toEqual([
      {
        kind: 'added',
        s: 'ex:ana',
        p: 'org:memberOf',
        o: 'res:payments',
        citations: [2],
        status: undefined,
      },
      {
        kind: 'superseded',
        s: 'ex:ana',
        p: 'org:memberOf',
        o: 'res:platform',
        citations: [1],
        status: undefined,
      },
      {
        kind: 'retracted',
        s: 'ex:ana',
        p: 'ex:nickname',
        o: '"A"',
        citations: [1],
        status: undefined,
      },
    ]);
  });

  it('reports nothing for equal reads, whatever the citations', () => {
    expect(factChanges([fact('a', 'b', 1)], [fact('a', 'b', 9)], 'ex:ana')).toEqual([]);
    expect(factChanges(undefined, undefined, 'ex:ana')).toEqual([]);
  });

  it('treats an entity that did not exist before as all added', () => {
    expect(factChanges(undefined, [fact('a', 'b')], 'ex:ana').map((c) => c.kind)).toEqual([
      'added',
    ]);
  });
});

describe('listed', () => {
  it('marks the count of a listing that stopped at its limit', () => {
    expect(listed(7)).toBe('7');
    expect(listed(LISTING_LIMIT - 1)).toBe(String(LISTING_LIMIT - 1));
    expect(listed(LISTING_LIMIT)).toBe(`${LISTING_LIMIT}+`);
    expect(AGENTS_QUERY).toContain(`LIMIT ${LISTING_LIMIT}`);
    expect(SOURCES_QUERY).toContain(`LIMIT ${LISTING_LIMIT}`);
  });
});

describe('source-specific review', () => {
  it('combines source, recording identity, scope and graph on the same citation', () => {
    const evidence = [
      { id: 1, graph: 'g', source: 'a', recordedBy: 'bob', scope: 'work' },
      { id: 2, graph: 'g', source: 'b', by: 'bob', scope: 'home' },
    ];
    expect(
      filterFacts(facts, evidence, { ...none, recorder: 'bob' }).every((f) => f.citation === 1),
    ).toBe(true);
    const f = { ...none, source: 'a', recorder: 'bob', scope: 'work' };
    expect(filterFacts(facts, evidence, f).map((x) => x.citation)).toEqual([1, 1]);
    expect(filterFacts(facts, evidence, { ...f, scope: 'home' })).toEqual([]);
    expect(historyOf([{ ...facts[0], graph: 'g', reifier: 'r' }], 'ex:ana', f)).toEqual([]);
  });
  it('requires a dated withdrawal for the same reifier and complete reads', () => {
    const r = {
      dataset: 'd',
      commit: 7,
      entities: [],
      prefixes: {},
      conflicts: [],
      truncated: false,
      citations: [{ id: 1, graph: 'g', reifier: 'r' }],
    };
    const change = factChanges([facts[0]], [], 'ex:ana')[0];
    const after = {
      ...r,
      commit: 8,
      superseded: [{ ...facts[0], graph: 'g', reifier: 'r', invalidatedAt: '2026-01-01' }],
    };
    expect(uncertainChange(change, r, r)).toBe(true);
    expect(uncertainChange(change, r, after)).toBe(false);
    expect(uncertainChange(change, r, { ...after, truncated: true })).toBe(true);
    expect(
      uncertainChange(change, r, {
        ...after,
        superseded: [{ ...after.superseded[0], reifier: 'other' }],
      }),
    ).toBe(true);
  });
  it('keeps zero distinct from missing or invalid confidence', () => {
    expect(['0', 0.72, '', undefined, 'bad'].map(confidence)).toEqual([
      '0.00',
      '0.72',
      'unknown',
      'unknown',
      'unknown',
    ]);
  });
});
