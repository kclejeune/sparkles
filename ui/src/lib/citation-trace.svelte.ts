// The reads behind an open citation chain (citations.ts): the current reports behind the
// cited points, the evidence of the cited facts at the commit they were read from, and how
// far the graph has moved since. Another sentence, a retry or closing gives up the reads of
// the one before, and one failed read leaves what the others found on screen.

import { ApiError } from './api';
import { recall, recallUnavailable } from './ask-api';
import { onBranch } from './branches';
import {
  citedReport,
  claimSeeds,
  commitOf,
  reportClaims,
  rowClaims,
  rowSeeds,
  withEvidence,
  type CitationRequest,
  type CitedReport,
  type Claim,
} from './citations';
import { freshness, readGraphHead, sharedRead, type Freshness, type GraphHead } from './graph-head';
import * as gr from './graphrag';
import { readFailure, type ReadPhase } from './read-state.svelte';
import { isAbort, LatestRun } from './supersede';

/** The most reports whose text is read again for one sentence. */
const MAX_REPORTS = 8;

type ReportReads = Pick<typeof gr, 'communities' | 'community'>;

/** The reads of `currentReports`, shared between the badges of a page (`sharedGraphHead`). */
export const sharedReports = (who: string, seen: string): ReportReads => ({
  communities: (ds) => sharedRead(['reports', who, ds, seen], () => gr.communities(ds)),
  community: (ds, iri) => sharedRead(['report', who, ds, iri, seen], () => gr.community(ds, iri)),
});

/** Whether a report still describes the graph. */
export function reportFreshness(r: CitedReport, head: GraphHead | null): Freshness {
  if (r.replaced || r.status === 'stale') return 'stale';
  return freshness(r.builtFrom, head);
}

/** Whether all of the reports do. One whose commit is not known leaves it unknown. */
export function reportsFreshness(reports: CitedReport[], head: GraphHead | null): Freshness {
  const all = reports.map((r) => reportFreshness(r, head));
  if (all.includes('stale')) return 'stale';
  return !all.length || all.includes('unknown') ? 'unknown' : 'current';
}

/**
 * The cited reports as the reports graph has them now: their community, the commit they were
 * written from and their findings. A report it no longer lists was replaced by a later one.
 * Past `MAX_REPORTS` only the listed status is known, which still tells a stale one.
 */
export async function currentReports(
  ds: string,
  cited: CitedReport[],
  signal?: AbortSignal,
  read: ReportReads = gr,
): Promise<CitedReport[]> {
  const list = await read.communities(ds, signal);
  if (!list.available)
    throw new ApiError(403, 'Your access does not cover the data these reports were built from.');
  const listed = new Map(
    list.communities.flatMap((c) =>
      c.report ? [[c.report.iri, { iri: c.iri, status: c.report.status }] as const] : [],
    ),
  );
  return Promise.all(
    cited.map(async (r, i): Promise<CitedReport> => {
      const row = listed.get(r.iri);
      if (!row) return { ...r, replaced: true };
      const { iri } = row;
      if (i >= MAX_REPORTS) return { ...r, community: iri, status: row.status ?? r.status };
      const report = await read.community(ds, iri, signal).then(
        (c) => c.report,
        (e) => {
          if (e instanceof ApiError && e.status === 404) return null;
          throw e;
        },
      );
      // a build or a review between the two reads can replace it
      if (report?.iri !== r.iri) return { ...r, community: iri, replaced: true };
      const now = citedReport(report, iri);
      return { ...now, findings: r.findings.length ? r.findings : now.findings };
    }),
  );
}

type Stage = { phase: ReadPhase; error: unknown };
const LOADING: Stage = { phase: 'loading', error: null };
const READY: Stage = { phase: 'ready', error: null };

export class CitationTrace {
  request = $state.raw<CitationRequest | null>(null);
  claims = $state.raw<Claim[]>([]);
  reports = $state.raw<CitedReport[]>([]);
  evidence = $state.raw<Stage>(LOADING);
  reportRead = $state.raw<Stage>(READY);
  head = $state.raw<GraphHead | null>(null);
  headError = $state.raw<unknown>(null);
  headLoading = $state(false);
  /** The commit the answer read, when it is known. */
  readAt = $state<number | null>(null);
  /** Recall cut its list, so a fact without evidence may still have some. */
  truncated = $state(false);
  #runs = new LatestRun();

  open(request: CitationRequest) {
    this.#runs.abortAll();
    this.request = request;
    this.reports = request.reports;
    this.claims = reportClaims(request.points, request.reports);
    this.readAt = commitOf(request.at);
    this.truncated = false;
    this.head = null;
    this.headError = null;
    this.headLoading = false;
    this.reportRead = READY;
    this.evidence = request.note ? READY : LOADING;
    if (!request.note) void this.#load(request);
  }

  close() {
    this.#runs.abortAll();
    this.request = null;
  }

  retry() {
    if (this.request) this.open(this.request);
  }

  async #load(request: CitationRequest) {
    const owns = this.#runs.claim('trace');
    const signal = this.#runs.signal('trace')!;
    void this.#loadHead(request, owns, signal);
    // a finding comes from its open report, so only an answer's reports are read again
    if (request.what === 'answer' && request.reports.length) {
      this.reportRead = LOADING;
      try {
        const now = await currentReports(request.ds, request.reports, signal);
        if (!owns()) return;
        this.reports = now;
        this.claims = reportClaims(request.points, now);
        this.reportRead = READY;
      } catch (e) {
        if (!owns() || isAbort(e)) return;
        this.reportRead = { phase: readFailure(e, request.ds), error: e };
      }
    }
    await this.#loadEvidence(request, owns, signal);
  }

  async #loadHead(request: CitationRequest, owns: () => boolean, signal: AbortSignal) {
    this.headLoading = true;
    try {
      const head = await readGraphHead(onBranch(request.ds, request.branch), signal);
      if (owns()) this.head = head;
    } catch (e) {
      if (owns() && !isAbort(e)) this.headError = e;
    } finally {
      if (owns()) this.headLoading = false;
    }
  }

  async #loadEvidence(request: CitationRequest, owns: () => boolean, signal: AbortSignal) {
    const target = onBranch(request.ds, request.branch);
    const reason = recallUnavailable(target);
    if (reason) {
      this.evidence = { phase: 'unsupported', error: new Error(reason) };
      return;
    }
    const read = (seeds: string[], at: string | undefined) =>
      recall(target, { seeds, hops: 0, maxTriples: 200, at, reasoning: request.reasoning }, signal);
    if (request.rows.length) {
      const seeds = rowSeeds(request.rows);
      if (!seeds.length) {
        this.evidence = READY;
        return;
      }
      try {
        const r = await read(seeds, request.at);
        if (!owns()) return;
        this.claims = rowClaims(request.rows, r);
        // without a selector the evidence comes from the head, which says nothing about the answer
        if (request.at) this.readAt = r.commit ?? this.readAt;
        this.truncated = r.truncated;
        this.evidence = READY;
      } catch (e) {
        if (owns() && !isAbort(e)) this.evidence = { phase: readFailure(e, request.ds), error: e };
      }
      return;
    }
    // each report's facts at the commit that report was written from
    const base = this.claims;
    let truncated = false;
    let failed: unknown = null;
    const parts = await Promise.all(
      this.reports.map(async (report) => {
        const mine = base.filter((c) => c.report === report.iri);
        const seeds = claimSeeds(mine);
        if (!seeds.length) return mine.map((c): Claim => ({ ...c, lookup: 'missing' }));
        try {
          const at = report.builtFrom != null ? `commit:${report.builtFrom}` : undefined;
          const r = await read(seeds, at);
          truncated ||= r.truncated;
          return withEvidence(mine, r);
        } catch (e) {
          failed ??= e;
          return mine.map((c): Claim => ({ ...c, lookup: 'failed', error: e }));
        }
      }),
    );
    if (!owns()) return;
    // the reports answer in their own order, and the cited facts stay first
    const found = new Map(parts.flat().map((c) => [c.key, c]));
    this.claims = base.map((c) => found.get(c.key) ?? c);
    this.truncated = truncated;
    this.evidence = failed ? { phase: readFailure(failed, request.ds), error: failed } : READY;
  }

  /** Whether a report still describes the graph. */
  reportFreshness(r: CitedReport): Freshness {
    return reportFreshness(r, this.head);
  }

  /** Whether the graph still is what the sentence was written from. */
  freshness: Freshness = $derived.by(() => {
    if (!this.reports.length) return freshness(this.readAt, this.head);
    return reportsFreshness(this.reports, this.head);
  });

  /** The state of the whole chain: a failed read first, then whether it is out of date. */
  phase: ReadPhase = $derived.by(() => {
    for (const s of [this.reportRead, this.evidence])
      if (s.phase !== 'ready' && s.phase !== 'loading') return s.phase;
    if (this.reportRead.phase === 'loading' || this.evidence.phase === 'loading') return 'loading';
    return this.freshness === 'stale' ? 'stale' : 'ready';
  });
}
