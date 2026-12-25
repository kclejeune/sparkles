// The provenance chain of a cited sentence: answer sentence → claim or triple → passage or
// document → source → commit. The Ask thread, the Query page's answers and the community
// reports each describe what a sentence cites as a `CitationRequest`; `citation-trace.svelte.ts`
// reads the evidence behind it. No Svelte here.

import type { SparklesResult, Term } from './api';
import { summaryParts, type SummaryPart } from './ask';
import type { AskGlobal, AskPoint, RecallCitation, RecallResult } from './ask-api';
import { recallReasoning, turnRevision, type ThreadTurn } from './ask-thread';
import { parseCompact } from './compact';
import type { Report } from './graphrag';
import { termKey } from './rdf';
import { findingSignals, querySignals, reportSignals, type Signal } from './retrieval';

// --- the sentences of an answer ---------------------------------------------------------

/** A sentence of an answer, cut at its markers, and what it cites (1-based). */
export type AnswerSentence = { text: string; parts: SummaryPart[]; cites: number[] };

/**
 * The sentences of an answer, whose texts join to the whole. They are cut as the server cuts
 * them for `uncitedSentences`: a marker right after a sentence's stop belongs to it.
 */
export function answerSentences(text: string, citations: number[]): AnswerSentence[] {
  const out: AnswerSentence[] = [];
  const stop = /[.!?](?=\s|$)(?:\s*\[[^\]]*\])*/g;
  const push = (s: string) => {
    if (!s) return;
    const parts = summaryParts(s, citations);
    out.push({ text: s, parts, cites: [...new Set(parts.flatMap((p) => p.rows ?? []))] });
  };
  let last = 0;
  for (const m of text.matchAll(stop)) {
    push(text.slice(last, m.index + m[0].length));
    last = m.index + m[0].length;
  }
  push(text.slice(last));
  return out;
}

/** A sentence without its markers, for quoting. */
export const plainSentence = (s: AnswerSentence) =>
  s.parts
    .filter((p) => !p.rows)
    .map((p) => p.text)
    .join('')
    .replace(/\s+/g, ' ')
    .replace(/ ([.,;!?])/g, '$1')
    .trim();

// --- what a sentence cites --------------------------------------------------------------

export type Triple = { s: Term; p: Term; o: Term };

export type CitedFinding = {
  iri: string | null;
  text: string;
  cites: string[];
  claims: string[];
  decisions: string[];
};

/** A community report behind a sentence. */
export type CitedReport = {
  iri: string;
  title: string;
  status?: string;
  /** Its community, once the reports graph was read. */
  community?: string;
  /** The commit the report was written from. */
  builtFrom?: number | null;
  /** The reports graph no longer lists it as a current report. */
  replaced?: boolean;
  findings: CitedFinding[];
};

export type CitedRow = { n: number; cells: { name: string; term: Term }[] };

export type CitationRequest = {
  what: 'answer' | 'finding';
  sentence: string;
  /** The dataset, without a branch. */
  ds: string;
  branch?: string | null;
  /** The state the answer read, as an `at` selector. */
  at?: string;
  rows: CitedRow[];
  points: Pick<AskPoint, 'n' | 'text' | 'reports' | 'findings'>[];
  reports: CitedReport[];
  /** Why what the sentence cites cannot be shown; nothing is read then. */
  note?: string;
  reasoning?: boolean;
  retrieval: Signal[];
  /** The control that opened the chain, which gets the focus back. */
  opener?: HTMLElement;
};

/** One fact behind a sentence. */
export type Claim = {
  key: string;
  triple: Triple | null;
  /** The cited term, when it is not a triple: a reifier, or a finding of another report. */
  ref?: string;
  /**
   * `cited`: by a finding the sentence names. `context`: by another finding of a report it
   * used. `row`: stated by a cited row. `about`: only about a cited row's entities.
   */
  role: 'cited' | 'context' | 'row' | 'about';
  report?: string;
  finding?: string;
  claims: string[];
  decisions: string[];
  evidence: RecallCitation[];
  /**
   * Whether its evidence was read. `missing`: the bounded read did not return the fact, which
   * does not mean that it has no source. `failed`: the read failed. Unset until then.
   */
  lookup?: 'read' | 'missing' | 'failed';
  /** Why its own read failed. */
  error?: unknown;
  /** The commit its evidence was read at. */
  readAt?: number;
};

export const tripleKey = (t: Triple) => `${termKey(t.s)} ${termKey(t.p)} ${termKey(t.o)}`;

/** The triple of an N-Triples triple term, or null for any other term. */
export function citedTriple(cite: string): Triple | null {
  const t = parseCompact(cite.trim());
  return t.type === 'triple'
    ? { s: t.value.subject, p: t.value.predicate, o: t.value.object }
    : null;
}

const plainIri = (s: string) => s.trim().replace(/^<([^<>]*)>$/, '$1');

/**
 * The findings of a report that a request's points name. When they name none of them, the
 * report's findings are only context: what the sentence took from it is not recorded.
 */
function usedFindings(r: CitedReport, points: CitationRequest['points']) {
  // a finding opened from its own report is itself what is traced
  if (!points.length) return { role: 'cited' as const, findings: r.findings };
  const named = new Set(points.flatMap((p) => p.findings));
  const used = r.findings.filter((f) => f.iri != null && named.has(f.iri));
  return used.length
    ? { role: 'cited' as const, findings: used }
    : { role: 'context' as const, findings: r.findings };
}

/** The facts that the cited reports' findings name, those the sentence cites first. */
export function reportClaims(points: CitationRequest['points'], reports: CitedReport[]): Claim[] {
  const out = new Map<string, Claim>();
  for (const r of reports) {
    const { role, findings } = usedFindings(r, points);
    for (const f of findings)
      for (const cite of f.cites) {
        const triple = citedTriple(cite);
        const ref = triple ? undefined : plainIri(cite);
        const key = `${r.iri} ${triple ? tripleKey(triple) : ref}`;
        if (out.has(key)) continue;
        out.set(key, {
          key,
          triple,
          ref,
          role,
          report: r.iri,
          finding: f.text,
          claims: f.claims,
          decisions: f.decisions,
          evidence: [],
        });
      }
  }
  const all = [...out.values()];
  return [...all.filter((c) => c.role === 'cited'), ...all.filter((c) => c.role !== 'cited')];
}

/** The entities whose facts are read for claims, at most the 20 seeds a recall takes. */
export function claimSeeds(claims: Claim[]): string[] {
  const out = new Set<string>();
  for (const c of claims) if (c.triple?.s.type === 'uri') out.add(c.triple.s.value);
  return [...out].slice(0, 20);
}

export function rowSeeds(rows: CitedRow[]): string[] {
  const out = new Set<string>();
  for (const r of rows) for (const c of r.cells) if (c.term.type === 'uri') out.add(c.term.value);
  return [...out].slice(0, 20);
}

type RecalledFact = { triple: Triple; citation: RecallCitation };

function recalledFacts(r: RecallResult): RecalledFact[] {
  // the prefixes that shorten a source are the result's own, so it is written out here
  const full = (s: string) => {
    const t = parseCompact(s, r.prefixes);
    return t.type === 'triple' ? s : t.value;
  };
  const byId = new Map(
    r.citations.map((c) => [
      String(c.id),
      { ...c, ...(c.source ? { source: full(c.source) } : {}) },
    ]),
  );
  return r.entities.flatMap((e) =>
    e.facts.flatMap((f) => {
      const citation = byId.get(String(f.citation));
      const term = (s: string) => parseCompact(s, r.prefixes);
      return citation ? [{ triple: { s: term(f.s), p: term(f.p), o: term(f.o) }, citation }] : [];
    }),
  );
}

/** `claims` with the citations a recall gives for the same triples or the same reifiers. */
export function withEvidence(claims: Claim[], r: RecallResult): Claim[] {
  const byTriple = new Map<string, RecallCitation[]>();
  const byReifier = new Map<string, RecalledFact>();
  for (const f of recalledFacts(r)) {
    const k = tripleKey(f.triple);
    byTriple.set(k, [...(byTriple.get(k) ?? []), f.citation]);
    if (f.citation.reifier) {
      const reifier = parseCompact(f.citation.reifier, r.prefixes);
      if (reifier.type === 'uri') byReifier.set(reifier.value, f);
    }
  }
  return claims.map((c) => {
    const f = c.ref ? byReifier.get(c.ref) : undefined;
    const evidence = c.triple ? byTriple.get(tripleKey(c.triple)) : f && [f.citation];
    if (!evidence) return { ...c, lookup: 'missing' };
    return { ...c, triple: c.triple ?? f!.triple, evidence, lookup: 'read', readAt: r.commit };
  });
}

/** The most facts listed for a cited row. */
export const MAX_ROW_CLAIMS = 30;

/**
 * The recalled facts about the entities of the cited rows. A fact that also has its object in
 * the same row is what the row states, and comes first; then those with a source.
 */
export function rowClaims(rows: CitedRow[], r: RecallResult): Claim[] {
  const cells = rows.map((x) => new Set(x.cells.map((c) => termKey(c.term))));
  const out = new Map<string, Claim>();
  for (const { triple, citation } of recalledFacts(r)) {
    const key = tripleKey(triple);
    const held = out.get(key);
    if (held) {
      held.evidence.push(citation);
      continue;
    }
    const [s, o] = [termKey(triple.s), termKey(triple.o)];
    out.set(key, {
      key,
      triple,
      role: cells.some((c) => c.has(s) && c.has(o)) ? 'row' : 'about',
      claims: [],
      decisions: [],
      evidence: [citation],
      lookup: 'read',
      readAt: r.commit,
    });
  }
  const rank = (c: Claim) =>
    (c.role === 'row' ? 0 : 2) + (c.evidence.some((e) => e.quote || e.source) ? 0 : 1);
  return [...out.values()].sort((a, b) => rank(a) - rank(b));
}

// --- requests ---------------------------------------------------------------------------

/** The cited rows of a result, as the chain shows them. */
export function citedRows(
  cites: number[],
  vars: string[],
  rows: (Term | null)[][] | undefined,
): CitedRow[] {
  return cites.flatMap((n) => {
    const row = rows?.[n - 1];
    if (!row) return [];
    return [
      { n, cells: row.flatMap((term, i) => (term ? [{ name: vars[i] ?? String(i), term }] : [])) },
    ];
  });
}

/** The points a sentence of a global answer cites, and the reports they came from. */
export function globalCitation(
  cites: number[],
  g: AskGlobal,
): Pick<CitationRequest, 'points' | 'reports'> {
  const points = g.points.filter((p) => cites.includes(p.n));
  const wanted = new Set(points.flatMap((p) => p.reports));
  const known = new Map(g.reports.map((r) => [r.iri, r]));
  return {
    points,
    reports: [...wanted].map((iri) => {
      const r = known.get(iri);
      return {
        iri,
        title: r?.title ?? iri,
        ...(r?.status ? { status: r.status } : {}),
        ...(r?.sourceCommit != null ? { builtFrom: r.sourceCommit } : {}),
        findings: (r?.findings ?? []).map((f) => ({
          iri: f.iri,
          text: f.text,
          cites: f.cites,
          claims: f.claims ?? [],
          decisions: f.decisions ?? [],
        })),
      };
    }),
  };
}

/** The reports behind the points a global answer cites, or all it used when it cites none. */
export function answerReports(g: AskGlobal, cites: number[]): CitedReport[] {
  const cited = globalCitation(cites, g).reports;
  return cited.length
    ? cited
    : g.reports.map((r) => ({
        iri: r.iri,
        title: r.title,
        ...(r.sourceCommit != null ? { builtFrom: r.sourceCommit } : {}),
        findings: [],
      }));
}

/** A community report as the chain needs it, with all of its findings. */
export function citedReport(r: Report, community: string): CitedReport {
  return {
    iri: r.iri,
    title: r.title ?? community,
    status: r.status,
    community,
    builtFrom: r.sourceCommit,
    findings: r.findings.map((f) => ({
      iri: null,
      text: f.text,
      cites: f.cites,
      claims: f.claims ?? [],
      decisions: f.decisions ?? [],
    })),
  };
}

/** The request of finding `i` of a community report. */
export function findingCitation(
  ds: string,
  report: Report,
  community: string,
  i: number,
  opener?: HTMLElement,
): CitationRequest {
  const cited = citedReport(report, community);
  return {
    what: 'finding',
    sentence: report.findings[i].text,
    ds,
    rows: [],
    points: [],
    reports: [{ ...cited, findings: [cited.findings[i]] }],
    retrieval: findingSignals(),
    opener,
  };
}

/** The rows a result's citations number, also those of a graph result. */
function resultRows(r: SparklesResult | undefined): { vars: string[]; rows?: (Term | null)[][] } {
  if (r?.rows) return { vars: r.vars ?? [], rows: r.rows };
  return {
    vars: ['subject', 'predicate', 'object', 'graph'],
    rows: r?.quads ?? r?.triples,
  };
}

const NOTE_FALLBACK =
  'The rows on screen are from the current state, so they cannot show what the answer cited.';
const NOTE_ROWS =
  'The cited rows are not on screen. Rows are not kept with an answer, so run its query again to trace it.';

/** The request of a sentence that cites rows of a query's result. */
export function rowCitation(o: {
  sentence: string;
  cites: number[];
  result: SparklesResult | undefined;
  ds: string;
  branch?: string | null;
  at?: string;
  reasoning?: boolean;
  /** The query that chose the rows. */
  query?: string;
  /** The rows are not those the answer read. */
  fallback?: boolean;
  opener?: HTMLElement;
}): CitationRequest {
  const { vars, rows: all } = resultRows(o.fallback ? undefined : o.result);
  const rows = citedRows(o.cites, vars, all);
  return {
    what: 'answer',
    sentence: o.sentence,
    ds: o.ds,
    branch: o.branch,
    at: o.at,
    rows,
    points: [],
    reports: [],
    ...(o.fallback ? { note: NOTE_FALLBACK } : rows.length ? {} : { note: NOTE_ROWS }),
    reasoning: o.reasoning,
    retrieval: querySignals({ branch: o.branch, at: o.at }, o.query),
    opener: o.opener,
  };
}

/** The request of a sentence that cites points of a global answer. */
export function pointCitation(o: {
  sentence: string;
  cites: number[];
  global: AskGlobal;
  ds: string;
  opener?: HTMLElement;
}): CitationRequest {
  return {
    what: 'answer',
    sentence: o.sentence,
    ds: o.ds,
    rows: [],
    ...globalCitation(o.cites, o.global),
    retrieval: reportSignals(o.global, o.cites),
    opener: o.opener,
  };
}

/** The request of a cited sentence of an Ask turn. */
export function turnCitation(
  t: ThreadTurn,
  ds: string,
  sentence: string,
  cites: number[],
  opener?: HTMLElement,
): CitationRequest {
  if (t.global) return pointCitation({ sentence, cites, global: t.global, ds, opener });
  return rowCitation({
    sentence,
    cites,
    result: t.result?.results,
    ds,
    branch: t.branch,
    at: turnRevision(t),
    reasoning: recallReasoning(t),
    query: t.result?.query,
    fallback: t.fallbackRows,
    opener,
  });
}

/** The commit number of a `commit:N` selector. */
export function commitOf(at: string | null | undefined): number | null {
  const m = /^(?:commit:)?(\d+)$/.exec(at ?? '');
  return m ? Number(m[1]) : null;
}
