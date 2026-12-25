import { describe, expect, it } from 'vitest';
import type { AskGlobal, RecallResult } from './ask-api';
import type { ThreadTurn } from './ask-thread';
import {
  answerSentences,
  citedTriple,
  commitOf,
  plainSentence,
  reportClaims,
  rowClaims,
  rowSeeds,
  turnCitation,
  withEvidence,
  type CitedReport,
} from './citations';

const EX = 'http://example.org/';
const cite = (s: string, p: string, o: string) => `<<( <${EX}${s}> <${EX}${p}> <${EX}${o}> )>>`;

describe('answerSentences', () => {
  const cut = (text: string, cites: number[]) =>
    answerSentences(text, cites).map((s) => [s.text, s.cites]);

  it('gives a marker after the stop to the sentence before, as the server does', () => {
    expect(cut('Payments lead [1]. Nobody knows why. Platform runs builds. [2]', [1, 2])).toEqual([
      ['Payments lead [1].', [1]],
      [' Nobody knows why.', []],
      [' Platform runs builds. [2]', [2]],
    ]);
  });
  it('keeps decimals whole, joins to the whole text and ignores uncited markers', () => {
    const text = 'It grew 3.5 times [1, 3]! Did it [9]?\nYes';
    const s = answerSentences(text, [1, 3]);
    expect(s.map((x) => x.cites)).toEqual([[1, 3], [], []]);
    expect(s.map((x) => x.text).join('')).toBe(text);
  });
  it('quotes a sentence without its markers', () => {
    const [s] = answerSentences('Ana [1] and Kai [2] are in [1–2].', [1, 2]);
    expect(plainSentence(s)).toBe('Ana and Kai are in.');
  });
});

const report: CitedReport = {
  iri: 'urn:r',
  title: 'R',
  findings: [
    { iri: 'urn:r#1', text: 'One', cites: [cite('a', 'p', 'b')], claims: ['urn:c'], decisions: [] },
    { iri: 'urn:r#2', text: 'Two', cites: ['<urn:reifier>'], claims: [], decisions: [] },
  ],
};
const recalled = (over: Partial<RecallResult> = {}): RecallResult => ({
  dataset: 'org',
  commit: 7,
  entities: [
    {
      iri: 'ex:a',
      types: [],
      hop: 0,
      facts: [
        { s: 'ex:a', p: 'ex:q', o: '"x"', citation: 2 },
        { s: 'ex:a', p: 'ex:p', o: 'ex:b', citation: 1 },
        { s: 'ex:a', p: 'ex:p', o: 'ex:b', citation: 3 },
      ],
    },
  ],
  citations: [
    { id: 1, graph: 'urn:g', source: 'ex:doc', quote: 'a p b' },
    { id: 2, graph: 'default', reifier: '<urn:reifier>' },
    { id: 3, graph: 'urn:h' },
  ],
  conflicts: [],
  truncated: false,
  prefixes: { ex: EX },
  ...over,
});

describe('claims', () => {
  it('reads N-Triples triple terms and nothing else', () => {
    expect(citedTriple(cite('a', 'p', 'b'))?.o).toEqual({ type: 'uri', value: `${EX}b` });
    expect(citedTriple('<urn:reifier>')).toBeNull();
  });
  it('cites only the findings the points name, and marks the others as context', () => {
    const point = { n: 1, text: '', reports: ['urn:r'], findings: ['urn:r#1'] };
    expect(reportClaims([point], [report]).map((c) => c.finding)).toEqual(['One']);
    const roles = (findings: string[], reports = [report]) =>
      reportClaims([{ ...point, findings }], reports).map((c) => c.role);
    expect(roles([])).toEqual(['context', 'context']);
    expect(roles(['urn:elsewhere'])).toEqual(['context', 'context']);
    // a named finding that cites nothing does not borrow the facts of another one
    const bare = {
      ...report,
      findings: [{ ...report.findings[0], cites: [] }, report.findings[1]],
    };
    expect(roles(['urn:r#1'], [bare])).toEqual([]);
    const other = { ...report, iri: 'urn:other', findings: [{ ...report.findings[0], iri: null }] };
    expect(roles(['urn:r#1'], [other, report])).toEqual(['cited', 'context']);
  });
  it('tells a fact the read left out from one without a source', () => {
    const r = recalled({ entities: [] });
    const [one, two] = withEvidence(reportClaims([], [report]), r);
    expect([one.lookup, one.readAt, two.lookup]).toEqual(['missing', undefined, 'missing']);
    expect(withEvidence(reportClaims([], [report]), recalled())[0].lookup).toBe('read');
  });
  it('joins evidence by triple and by reifier, with the source written out', () => {
    const [one, two] = withEvidence(reportClaims([], [report]), recalled());
    expect(one.evidence.map((e) => e.graph)).toEqual(['urn:g', 'urn:h']);
    expect(one.evidence[0].source).toBe(`${EX}doc`);
    expect([one.readAt, one.claims]).toEqual([7, ['urn:c']]);
    expect(two.triple?.p).toEqual({ type: 'uri', value: `${EX}q` });
  });
  it('puts the facts a row states before those about its entities', () => {
    const rows = [
      {
        n: 1,
        cells: [
          { name: 's', term: { type: 'uri' as const, value: `${EX}a` } },
          { name: 'v', term: { type: 'literal' as const, value: 'x' } },
        ],
      },
    ];
    expect(rowSeeds(rows)).toEqual([`${EX}a`]);
    const claims = rowClaims(rows, recalled());
    expect(claims.map((c) => [c.role, c.evidence.length])).toEqual([
      ['row', 1],
      ['about', 2],
    ]);
  });
});

describe('turnCitation', () => {
  const turn = (over: Partial<ThreadTurn>): ThreadTurn => ({
    key: 'k',
    question: 'q',
    status: 'done',
    trail: [],
    ...over,
  });
  const rows = [[{ type: 'uri' as const, value: `${EX}a` }]];
  const result = { commit: 4, results: { vars: ['s'], rows } } as never;

  it('carries the cited rows, the branch and the commit the answer read', () => {
    const r = turnCitation(turn({ result, branch: 'dev' }), 'org', 'S', [1, 5]);
    expect(r).toMatchObject({ ds: 'org', branch: 'dev', at: 'commit:4' });
    expect(r.note).toBeUndefined();
    expect(r.rows.map((x) => x.n)).toEqual([1]);
  });
  it('traces nothing from rows the answer did not read, or that were not kept', () => {
    expect(turnCitation(turn({ result, fallbackRows: true }), 'org', 'S', [1])).toMatchObject({
      rows: [],
      note: expect.stringContaining('current state'),
    });
    expect(turnCitation(turn({ result: { commit: 4 } }), 'org', 'S', [1]).note).toMatch(/not kept/);
  });
  it('follows the cited points of a global answer to their reports', () => {
    const global = {
      points: [
        { n: 1, text: 'P', score: 90, reports: ['urn:r'], findings: ['urn:r#1'] },
        { n: 2, text: 'Q', score: 10, reports: ['urn:x'], findings: [] },
      ],
      reports: [
        { iri: 'urn:r', title: 'R', level: 0, status: 'reviewed', sourceCommit: 3, findings: [] },
      ],
      global: { ranking: 'rating' },
    } as AskGlobal;
    const r = turnCitation(turn({ global }), 'org', 'S', [1]);
    expect([r.points.map((p) => p.n), r.reports.map((x) => x.iri)]).toEqual([[1], ['urn:r']]);
    // the evidence of a report is read at the commit the report was written from
    expect(r.reports[0].builtFrom).toBe(3);
  });
});

it('reads the number of a commit selector only', () => {
  expect([commitOf('commit:4'), commitOf('snapshot:4'), commitOf(undefined)]).toEqual([
    4,
    null,
    null,
  ]);
});
