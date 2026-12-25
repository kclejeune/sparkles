import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import * as api from './api';
import * as askApi from './ask-api';
import { CitationTrace, currentReports, reportsFreshness } from './citation-trace.svelte';
import type { CitationRequest, CitedReport } from './citations';
import * as gr from './graphrag';

const EX = 'http://example.org/';
const cites = [`<<( <${EX}a> <${EX}p> <${EX}b> )>>`];
const recalled = (commit: number, quote = 'q'): askApi.RecallResult => ({
  dataset: 'org',
  commit,
  entities: [
    {
      iri: `<${EX}a>`,
      types: [],
      hop: 0,
      facts: [{ s: `<${EX}a>`, p: `<${EX}p>`, o: `<${EX}b>`, citation: 1 }],
    },
  ],
  citations: [{ id: 1, graph: 'default', quote }],
  conflicts: [],
  truncated: false,
  prefixes: {},
});
const rowRequest = (over: Partial<CitationRequest> = {}): CitationRequest => ({
  what: 'answer',
  sentence: 'S',
  ds: 'org',
  at: 'commit:4',
  rows: [{ n: 1, cells: [{ name: 's', term: { type: 'uri', value: `${EX}a` } }] }],
  points: [],
  reports: [],
  retrieval: [],
  ...over,
});
const cited: CitedReport = {
  iri: 'urn:r',
  title: 'R',
  findings: [{ iri: 'urn:f', text: 'F', cites, claims: [], decisions: [] }],
};
const reportRequest = () =>
  rowRequest({
    at: undefined,
    rows: [],
    points: [{ n: 1, text: 'P', reports: ['urn:r'], findings: ['urn:f'] }],
    reports: [cited],
  });
const listed = (iri: string, available = true) =>
  ({ available, communities: [{ iri: 'urn:c', report: { iri } }] }) as gr.Communities;
const community = (iri: string, sourceCommit: number) =>
  ({
    iri: 'urn:c',
    report: { iri, title: 'R', status: 'reviewed', sourceCommit, findings: [] },
  }) as unknown as gr.Community;
const headAt = (seq: number) =>
  vi.spyOn(api, 'commits').mockResolvedValue({
    head: seq,
    complete: true,
    commits: [{ seq, kind: 'update' }],
    next: null,
  } as api.CommitPage);

let trace: CitationTrace;
beforeEach(() => (trace = new CitationTrace()));
afterEach(() => {
  trace.close();
  vi.restoreAllMocks();
});
const settled = () => vi.waitFor(() => expect(trace.phase).not.toBe('loading'));

describe('an answer over rows', () => {
  it('reads the evidence at the answer’s commit and goes stale once the graph moves', async () => {
    headAt(4);
    const recall = vi.spyOn(askApi, 'recall').mockResolvedValue(recalled(4));
    trace.open(rowRequest());
    expect(trace.phase).toBe('loading');
    await vi.waitFor(() => expect(trace.freshness).toBe('current'));
    await settled();
    expect(recall.mock.calls[0][1]).toMatchObject({ seeds: [`${EX}a`], at: 'commit:4' });
    expect([trace.phase, trace.claims[0].evidence[0].quote]).toEqual(['ready', 'q']);
    headAt(9);
    trace.retry();
    await vi.waitFor(() => expect(trace.phase).toBe('stale'));
  });

  it('does not call an answer current when its commit is not known', async () => {
    headAt(9);
    vi.spyOn(askApi, 'recall').mockResolvedValue(recalled(9));
    trace.open(rowRequest({ at: undefined }));
    await settled();
    await vi.waitFor(() => expect(trace.head).not.toBeNull());
    expect([trace.readAt, trace.freshness]).toEqual([null, 'unknown']);
  });

  it.each([
    [new ApiError(403, 'no'), 'unauthorized'],
    [new ApiError(501, 'no'), 'unsupported'],
    [new ApiError(410, 'gone'), 'unavailable'],
  ])('tells %s apart', async (e, phase) => {
    headAt(4);
    vi.spyOn(askApi, 'recall').mockRejectedValue(e);
    trace.open(rowRequest());
    await settled();
    expect([trace.phase, trace.evidence.error]).toEqual([phase, e]);
  });

  it('recalls the evidence on the branch the answer read', async () => {
    headAt(4);
    const recall = vi.spyOn(askApi, 'recall').mockResolvedValue(recalled(4));
    trace.open(rowRequest({ branch: 'dev' }));
    await settled();
    expect(trace.phase).toBe('ready');
    expect(recall.mock.calls.map((c) => c[0])).toEqual(['org@dev']);
  });

  it('reads nothing for a sentence whose rows are gone', () => {
    const commits = headAt(4);
    trace.open(rowRequest({ rows: [], note: 'gone' }));
    expect(commits).not.toHaveBeenCalled();
  });

  it('drops the reply of a sentence that another one replaced', async () => {
    headAt(4);
    const late = Promise.withResolvers<askApi.RecallResult>();
    const recall = vi
      .spyOn(askApi, 'recall')
      .mockReturnValueOnce(late.promise)
      .mockResolvedValueOnce(recalled(5, 'new'));
    trace.open(rowRequest());
    await vi.waitFor(() => expect(recall).toHaveBeenCalledTimes(1));
    trace.open(rowRequest({ at: 'commit:5' }));
    expect(recall.mock.calls[0][2]?.aborted).toBe(true);
    await settled();
    late.resolve(recalled(4, 'old'));
    await late.promise;
    await Promise.resolve();
    expect([trace.readAt, trace.claims[0].evidence[0].quote]).toEqual([5, 'new']);
  });

  it('keeps the evidence when only the head cannot be read', async () => {
    vi.spyOn(api, 'commits').mockRejectedValue(new ApiError(403, 'no'));
    vi.spyOn(askApi, 'recall').mockResolvedValue(recalled(4));
    trace.open(rowRequest());
    await vi.waitFor(() => expect(trace.headError).not.toBeNull());
    await settled();
    expect([trace.phase, trace.freshness]).toEqual(['ready', 'unknown']);
  });
});

describe('an answer over reports', () => {
  it('reads each fact at the commit its report was built from', async () => {
    headAt(9);
    vi.spyOn(gr, 'communities').mockResolvedValue(listed('urn:r'));
    vi.spyOn(gr, 'community').mockResolvedValue(community('urn:r', 3));
    const recall = vi.spyOn(askApi, 'recall').mockResolvedValue(recalled(3));
    trace.open(reportRequest());
    await settled();
    expect(recall.mock.calls[0][1].at).toBe('commit:3');
    expect(trace.reports[0]).toMatchObject({ builtFrom: 3, community: 'urn:c' });
    await vi.waitFor(() => expect(trace.phase).toBe('stale'));
  });

  it('calls a report that is no longer listed stale, whatever the head says', async () => {
    vi.spyOn(api, 'commits').mockRejectedValue(new Error('offline'));
    vi.spyOn(gr, 'communities').mockResolvedValue(listed('urn:newer'));
    vi.spyOn(askApi, 'recall').mockResolvedValue(recalled(9));
    trace.open(reportRequest());
    await settled();
    expect([trace.reports[0].replaced, trace.phase]).toEqual([true, 'stale']);
  });

  it('keeps the cited facts on screen when the reports are refused', async () => {
    headAt(9);
    vi.spyOn(gr, 'communities').mockResolvedValue(listed('urn:r', false));
    vi.spyOn(askApi, 'recall').mockResolvedValue(recalled(9));
    trace.open(reportRequest());
    await settled();
    expect(trace.phase).toBe('unauthorized');
    expect(trace.claims[0].evidence).toHaveLength(1);
  });

  it('judges an answer by its own reports, and one unknown commit leaves it unknown', () => {
    const head = { head: 9, changedAt: 5, changedBy: 5 };
    const at = (...built: (number | null)[]) =>
      reportsFreshness(
        built.map((builtFrom) => ({ ...cited, builtFrom })),
        head,
      );
    // a build after commit 5 that kept the report of commit 3 does not refresh it
    expect([at(6, 3), at(6, 5), at(6, null), at()]).toEqual([
      'stale',
      'current',
      'unknown',
      'unknown',
    ]);
  });

  it('keeps the facts of a report whose evidence failed apart from those left out', async () => {
    headAt(9);
    vi.spyOn(gr, 'communities').mockResolvedValue(listed('urn:r'));
    vi.spyOn(gr, 'community').mockResolvedValue(community('urn:r', 3));
    const recall = vi.spyOn(askApi, 'recall').mockRejectedValueOnce(new ApiError(403, 'no'));
    trace.open(reportRequest());
    await settled();
    expect([trace.phase, trace.claims[0].lookup]).toEqual(['unauthorized', 'failed']);
    recall.mockResolvedValue({ ...recalled(3), entities: [] });
    trace.retry();
    await vi.waitFor(() => expect(trace.claims[0].lookup).toBe('missing'));
  });

  /** Two reports in this order: one that is only context, then one the sentence cites. */
  const mixed = (contextFacts = 1) => {
    const facts = Array.from(
      { length: contextFacts },
      (_, i) => `<<( <${EX}x${i}> <${EX}p> <${EX}b> )>>`,
    );
    const context: CitedReport = {
      iri: 'urn:ctx',
      title: 'C',
      findings: [{ iri: 'urn:other', text: 'O', cites: facts, claims: [], decisions: [] }],
    };
    vi.spyOn(gr, 'communities').mockResolvedValue({
      available: true,
      communities: ['urn:ctx', 'urn:r'].map((iri) => ({ iri: `${iri}:c`, report: { iri } })),
    } as gr.Communities);
    vi.spyOn(gr, 'community').mockImplementation(async (_, iri) =>
      iri === 'urn:ctx:c' ? community('urn:ctx', 2) : community('urn:r', 3),
    );
    return rowRequest({
      at: undefined,
      rows: [],
      points: [{ n: 1, text: 'P', reports: ['urn:ctx', 'urn:r'], findings: ['urn:f'] }],
      reports: [context, cited],
    });
  };

  it('keeps the cited fact first when a report that is only context is listed first', async () => {
    headAt(3);
    vi.spyOn(askApi, 'recall').mockResolvedValue(recalled(3));
    trace.open(mixed(31));
    await settled();
    expect(trace.claims).toHaveLength(32);
    expect(trace.claims[0]).toMatchObject({ role: 'cited', report: 'urn:r', lookup: 'read' });
    expect(trace.claims.slice(1).every((c) => c.role === 'context')).toBe(true);
  });

  it('keeps the failed read of one report from the facts of another', async () => {
    headAt(3);
    const no = new ApiError(403, 'no');
    vi.spyOn(askApi, 'recall').mockImplementation(async (_, o) => {
      if (o.at === 'commit:2') throw no;
      return { ...recalled(3), entities: [] };
    });
    trace.open(mixed());
    await settled();
    expect(trace.claims.map((c) => [c.report, c.lookup, c.error])).toEqual([
      ['urn:r', 'missing', undefined],
      ['urn:ctx', 'failed', no],
    ]);
  });

  it('finds a ninth report stale by its listed status, without reading its text', async () => {
    const many = Array.from({ length: 9 }, (_, i) => ({ ...cited, iri: `urn:r${i}` }));
    const list = (ninth: string) => ({
      available: true,
      communities: many.map((r, i) => ({
        iri: `urn:c${i}`,
        report: { iri: r.iri, status: i === 8 ? ninth : 'reviewed' },
      })),
    });
    const text = vi.fn(async (_: string, iri: string) => community(iri.replace('c', 'r'), 5));
    const read = (ninth: string) =>
      currentReports('org', many, undefined, {
        communities: async () => list(ninth) as gr.Communities,
        community: text,
      });
    const head = { head: 5, changedAt: 5, changedBy: 5 };
    expect(reportsFreshness(await read('stale'), head)).toBe('stale');
    expect(text).toHaveBeenCalledTimes(8);
    // its commit is not known, so it is not called current either
    expect(reportsFreshness(await read('reviewed'), head)).toBe('unknown');
  });

  it('takes a community that vanished between the reads as a replaced report', async () => {
    vi.spyOn(gr, 'communities').mockResolvedValue(listed('urn:r'));
    vi.spyOn(gr, 'community').mockRejectedValue(new ApiError(404, 'no such community'));
    await expect(currentReports('org', [cited])).resolves.toMatchObject([{ replaced: true }]);
  });
});
