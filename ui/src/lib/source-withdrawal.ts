// What stops being true when a source, a named graph or a claim is withdrawn. The server
// has no single answer to that question, so this module joins the ones it has: the dry run
// of the withdrawal with its entailment diff, the derivations of related inferences, the
// evidence dependents of a claim, and stored queries run on a draft branch. A result whose
// evidence is missing, cut or out of date is `unknown`, and is never counted as surviving.

import * as api from './api';
import type { SparklesResult, StoredQuery, Term } from './api';
import { splitTarget } from './branches';
import { parseNt, type CsTerm } from './changeset';
import { fmtInt } from './format';
import { termKey } from './rdf';
import { changed, listedRevision, sameRevision, type Revision } from './reviewed-revision';
import { isAbort } from './supersede';
import { isRequestedDraft, patchTerm } from './support-patch';
import {
  applyUpdate,
  confirmedReceipt,
  previewUpdate,
  type WritePreview,
} from './validation-overlay';
import { explainTriple, tripleKey, walk, type Derivation, type WhyResult } from './why';
import type { WhyTriple } from './why';

export type TargetKind = 'source' | 'graph' | 'claim';
export type WithdrawalTarget = { kind: TargetKind; iri: string };

export type Verdict = 'survives' | 'lost' | 'unknown';
export const VERDICTS: readonly Verdict[] = ['lost', 'survives', 'unknown'];

type ItemKind = 'fact' | 'inference' | 'answer' | 'assessment' | 'report';

/** One dependent result and what the withdrawal does to it. */
export type WithdrawalItem = {
  id: string;
  kind: ItemKind;
  verdict: Verdict;
  reason: string;
  triple?: WhyTriple;
  graph?: string;
  /** The name of a registered answer, or the IRI of an assessment or report. */
  name?: string;
  /** Rows of a registered answer that the withdrawal removes. */
  lostRows?: (Term | null)[][];
};

/** Results that a limit or a failed read keeps off the list. A null count is unknown. */
export type Gap = { verdict: Verdict; count: number | null; reason: string };

export type Withdrawal =
  | { via: 'update'; update: string }
  | { via: 'claim'; iri: string; digest: string; key: string };

export type WithdrawalPreview = {
  target: WithdrawalTarget;
  revision: Revision;
  write: Withdrawal;
  /** Quads the withdrawal deletes and adds. */
  removed: number;
  recorded: number;
  items: WithdrawalItem[];
  gaps: Gap[];
  notes: string[];
  /** Registered read queries that have not been compared. */
  queries: StoredQuery[];
  /** Whether query answers read materialized inferences, which a draft does not refresh. */
  materialized: boolean;
  canApply: boolean;
  /** Why the withdrawal cannot be confirmed. */
  blocked: string;
};

/** Inferences whose derivations one preview reads. */
export const INFERENCE_LIMIT = 40;
/** Facts of one source that a preview lists. */
export const FACT_LIMIT = 100;
/** Registered queries that one comparison runs. */
export const ANSWER_LIMIT = 20;
/** Rows of a registered answer that a comparison reads. */
export const ROW_LIMIT = 1000;
const CHANGE_LIMIT = 200;
const SEED_LIMIT = 50;
const EXPLAIN_TREES = 10;
const EXPLAIN_AT_ONCE = 4;

const INFERRED = 'urn:x-sparkles:inferred';
const enc = encodeURIComponent;

// --- the withdrawal write -----------------------------------------------------------

/** The reason an IRI cannot be a target, or an empty string. */
export function targetProblem({ kind, iri }: WithdrawalTarget): string {
  if (!iri) return 'Enter an IRI.';
  // eslint-disable-next-line no-control-regex
  if (!/^[A-Za-z][A-Za-z0-9+.-]*:[^\u0000-\u0020<>"{}|^`\\]*$/.test(iri))
    return 'Enter an absolute IRI without spaces.';
  if (kind === 'graph' && iri.startsWith('urn:x-sparkles:'))
    return 'Sparkles maintains this graph, so it cannot be withdrawn here.';
  return '';
}

const PREFIXES = `PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
`;

const iriRef = (value: string) => patchTerm({ type: 'uri', value });

/**
 * A reifier that cites `source` and no other that still stands. The passages it cites
 * (`#char=`) belong to a rendition of the source, and a reifier it derives from is another
 * fact, so neither is a second source. A source withdrawn earlier supports nothing.
 */
const solely = (v: string, source: string) => `?${v} prov:wasDerivedFrom ${source} .
    FILTER NOT EXISTS {
      ?${v} prov:wasDerivedFrom ?${v}Alt .
      FILTER(?${v}Alt != ${source} && !CONTAINS(STR(?${v}Alt), "#char="))
      FILTER NOT EXISTS { ?${v}Alt rdf:reifies ?${v}Fact }
      FILTER NOT EXISTS { GRAPH ?${v}AltG { ?${v}Alt prov:invalidatedAtTime ?${v}AltAt } }
    }`;
const live = (v: string) => `FILTER NOT EXISTS { ?${v} prov:wasInvalidatedBy ?${v}Done }`;
/** Another live reifier in the same graph that the withdrawal leaves alone. */
const otherSupport = (source: string) => `?k rdf:reifies <<( ?s ?p ?o )>> .
    ${live('k')}
    FILTER NOT EXISTS { ${solely('k', source)} }`;

/**
 * The update that withdraws a target. A named graph is dropped. A source keeps its records:
 * as a retraction does, the update deletes the facts that only this source supports and
 * marks the source and their reifiers invalidated. A source marked earlier keeps its first
 * time. The activity and time are fixed here, so the update that is confirmed is the one
 * that was previewed.
 */
export function withdrawalUpdate(
  { kind, iri }: WithdrawalTarget,
  stamp: { activity: string; at: string },
): string {
  if (kind === 'graph') return `DROP GRAPH ${iriRef(iri)}`;
  const source = iriRef(iri);
  const act = iriRef(stamp.activity);
  const at = `${JSON.stringify(stamp.at)}^^xsd:dateTime`;
  const activity = `${act} a prov:Activity ; rdfs:label "Source withdrawal" ; prov:used ${source} ;
    prov:startedAtTime ${at} .`;
  return `${PREFIXES}DELETE { GRAPH ?g { ?s ?p ?o } }
WHERE {
  GRAPH ?g {
    ?r rdf:reifies <<( ?s ?p ?o )>> .
    ${solely('r', source)}
    ${live('r')}
    ?s ?p ?o .
    FILTER NOT EXISTS { ${otherSupport(source)} }
  }
} ;
INSERT { GRAPH ?g {
  ${activity}
  ${source} prov:invalidatedAtTime ${at} .
} }
WHERE {
  GRAPH ?g { ?r rdf:reifies ?fact ; prov:wasDerivedFrom ${source} . ${live('r')} }
  FILTER NOT EXISTS { GRAPH ?any { ${source} prov:invalidatedAtTime ?before } }
} ;
INSERT { GRAPH ?g {
  ${activity}
  ?r prov:wasInvalidatedBy ${act} ; prov:invalidatedAtTime ${at} .
} }
WHERE {
  GRAPH ?g {
    ?r rdf:reifies ?fact .
    ${solely('r', source)}
    ${live('r')}
  }
}`;
}

/** The current facts that cite a source, and what else supports each one. */
export function sourceFactsQuery(iri: string): string {
  const source = iriRef(iri);
  return `${PREFIXES}SELECT DISTINCT ?g ?s ?p ?o ?supported ?elsewhere
WHERE {
  GRAPH ?g {
    ?r rdf:reifies <<( ?s ?p ?o )>> ; prov:wasDerivedFrom ${source} .
    ${live('r')}
    ?s ?p ?o .
  }
  BIND(EXISTS { GRAPH ?g { ${otherSupport(source)} } } AS ?supported)
  BIND(EXISTS { GRAPH ?h { ?s ?p ?o } FILTER(?h != ?g && ?h != <${INFERRED}>) } AS ?elsewhere)
}
LIMIT ${FACT_LIMIT + 1}`;
}

/** The facts recorded as resting on a fact that the withdrawal retires. */
export function restingFactsQuery(iri: string): string {
  const source = iriRef(iri);
  return `${PREFIXES}SELECT DISTINCT ?g ?s ?p ?o
WHERE {
  GRAPH ?w {
    ?r rdf:reifies ?fact .
    ${solely('r', source)}
    ${live('r')}
  }
  GRAPH ?g {
    ?d prov:wasDerivedFrom ?r ; rdf:reifies <<( ?s ?p ?o )>> .
    ${live('d')}
    ?s ?p ?o .
    FILTER NOT EXISTS { ?d prov:wasDerivedFrom ${source} }
  }
}
LIMIT ${FACT_LIMIT + 1}`;
}

// --- verdicts -----------------------------------------------------------------------

/** What a preview knows about the inferences, beyond the derivations themselves. */
export type InferenceEvidence = {
  /** Keys of the inferences the entailment diff lists as removed. */
  removed: ReadonlySet<string>;
  /** The diff names every removed inference. */
  complete: boolean;
  /** Whether the withdrawal deletes an asserted leaf. */
  touches: (leaf: Derivation) => boolean;
};

type Judgement = { verdict: Verdict; reason: string };

/** Judge one inference, or answer null when no derivation of it uses the target. */
export function judgeInference(
  triple: WhyTriple,
  why: WhyResult,
  evidence: InferenceEvidence,
): Judgement | null {
  if (evidence.removed.has(tripleKey(triple)))
    return { verdict: 'lost', reason: 'No derivation is left without the target.' };
  if (!why.ok) return { verdict: 'unknown', reason: why.message };
  const { trees, more, partial, stale, readAtHead } = why.explanation;
  if (stale !== false || readAtHead)
    return {
      verdict: 'unknown',
      reason: 'The recorded inferences are not current, so this derivation may be out of date.',
    };
  const nodes = trees.map((tree) => walk(tree));
  const used = nodes.some((tree) => tree.some((n) => n.kind === 'asserted' && evidence.touches(n)));
  const independent = nodes.some((tree) =>
    tree.every(
      (n) =>
        !n.missing &&
        (n.kind === 'axiom' ||
          n.kind === 'derived' ||
          (n.kind === 'asserted' && !evidence.touches(n))),
    ),
  );
  if (independent)
    return !used && !more && !partial
      ? null
      : { verdict: 'survives', reason: 'Another derivation does not use the target.' };
  if (evidence.complete)
    return {
      verdict: 'survives',
      reason: 'The program still derives it from the facts that remain.',
    };
  return {
    verdict: 'unknown',
    reason: 'The derivations found all use the target, and the search did not rule out others.',
  };
}

type Answer = { vars: string; rows: Map<string, { row: (Term | null)[]; count: number }> };

function answerOf(r: SparklesResult): Answer | null {
  const rows: (Term | null)[][] | undefined = r.quads ?? r.triples ?? r.rows;
  const out: Answer = { vars: JSON.stringify(r.vars ?? []), rows: new Map() };
  if (typeof r.boolean === 'boolean')
    out.rows.set(String(r.boolean), {
      row: [{ type: 'literal', value: String(r.boolean) }],
      count: 1,
    });
  else if (
    !rows ||
    r.meta.status === 'stopped' ||
    r.meta.truncated ||
    r.meta.describeTruncated ||
    r.meta.totalRows !== rows.length
  )
    return null;
  else
    for (const row of rows) {
      const key = JSON.stringify(row.map((t) => (t ? termKey(t) : null)));
      const seen = out.rows.get(key);
      if (seen) seen.count++;
      else out.rows.set(key, { row, count: 1 });
    }
  return out;
}

const blank = (t: Term | null): boolean =>
  t?.type === 'bnode' ||
  (t?.type === 'triple' && [t.value.subject, t.value.predicate, t.value.object].some(blank));

/** The rows of `a` that `b` lacks, repeats included. */
function missing(a: Answer, b: Answer): (Term | null)[][] {
  return [...a.rows].flatMap(([key, { row, count }]) =>
    Array.from({ length: Math.max(0, count - (b.rows.get(key)?.count ?? 0)) }, () => row),
  );
}

const rowWord = (n: number) => `${fmtInt(n)} row${n === 1 ? '' : 's'}`;

/**
 * Compare a registered answer with the same query on the draft. `registered` is the answer
 * as its readers get it, `before` the same commit read in the way the draft is read, and
 * `after` the draft. When the first two differ, the draft says nothing about the answer.
 */
export function judgeAnswer(
  registered: SparklesResult,
  before: SparklesResult,
  after: SparklesResult,
): Judgement & { lostRows?: (Term | null)[][] } {
  const [r, b, a] = [registered, before, after].map(answerOf);
  if (!r || !b || !a)
    return {
      verdict: 'unknown',
      reason: `The answer passes the ${fmtInt(ROW_LIMIT)}-row limit of this comparison.`,
    };
  if (r.vars !== b.vars || missing(r, b).length || missing(b, r).length)
    return {
      verdict: 'unknown',
      reason: 'Two reads of the current answer differ, so a comparison proves nothing.',
    };
  const lost = missing(b, a);
  const gained = missing(a, b);
  if (b.vars !== a.vars || [...lost, ...gained].some((row) => row.some(blank)))
    return {
      verdict: 'unknown',
      reason: 'The rows that differ hold blank nodes, which cannot be matched.',
    };
  const gains = gained.length ? ` The answer gains ${rowWord(gained.length)}.` : '';
  if (lost.length) {
    const total = [...b.rows.values()].reduce((n, x) => n + x.count, 0);
    return {
      verdict: 'lost',
      reason: `Loses ${fmtInt(lost.length)} of ${rowWord(total)}.${gains}`,
      lostRows: lost,
    };
  }
  return { verdict: 'survives', reason: `Every current row remains.${gains}` };
}

/** The size of a bucket: its listed items, and a total that is a lower bound for `open`. */
export function bucket(p: Pick<WithdrawalPreview, 'items' | 'gaps'>, verdict: Verdict) {
  const items = p.items.filter((i) => i.verdict === verdict);
  const gaps = p.gaps.filter((g) => g.verdict === verdict);
  return {
    items,
    gaps,
    total: items.length + gaps.reduce((n, g) => n + (g.count ?? 0), 0),
    open: gaps.some((g) => g.count === null),
  };
}

export const isIncomplete = (p: Pick<WithdrawalPreview, 'items' | 'gaps'>) => {
  const { total, open } = bucket(p, 'unknown');
  return open || total > 0;
};

// --- failures -----------------------------------------------------------------------

export type Failure = {
  state: 'stale' | 'unauthorized' | 'unsupported' | 'unavailable';
  message: string;
};

export const STALE =
  'The dataset changed after this preview was made. Preview the withdrawal again before confirming it.';

export function failureOf(e: unknown): Failure {
  const message = api.errorMessage(e);
  if (e instanceof Error && e.message === changed) return { state: 'stale', message: STALE };
  if (e instanceof api.ApiError) {
    if (e.status === 401 || e.status === 403)
      return { state: 'unauthorized', message: `This withdrawal is not permitted. ${message}` };
    if (
      e.status === 412 ||
      ['head-changed', 'target-changed', 'authority-changed'].includes(e.code ?? '')
    )
      return { state: 'stale', message: STALE };
    if ([405, 415, 501].includes(e.status) || e.code === 'unsupported-profile')
      return { state: 'unsupported', message };
  } else if (e instanceof Error && /does not support/.test(e.message))
    return { state: 'unsupported', message };
  return { state: 'unavailable', message };
}

// --- reads --------------------------------------------------------------------------

const toTerm = (t: CsTerm): Term =>
  t.type === 'iri'
    ? { type: 'uri', value: t.value }
    : t.type === 'bnode'
      ? t
      : {
          type: 'literal',
          value: t.value,
          ...(t.lang ? { 'xml:lang': t.lang } : {}),
          ...(t.datatype ? { datatype: t.datatype } : {}),
        };

/** The three terms of a projected triple in N-Triples, or null for a form not read here. */
export function parseTriple(text: string): WhyTriple | null {
  const m = /^(<[^>]*>|_:\S+)\s+(<[^>]*>)\s+(<[^>]*>|_:\S+|".*"\S*)\s*\.?\s*$/s.exec(text.trim());
  if (!m) return null;
  const [s, p, o] = m.slice(1).map((x) => toTerm(parseNt(x)));
  return { s, p, o };
}

type FactRow = Record<string, Term | undefined>;
const tripleOf = (row: FactRow): WhyTriple | null =>
  row.s && row.p && row.o ? { s: row.s, p: row.p, o: row.o } : null;
const isTrue = (t: Term | undefined) => t?.type === 'literal' && /^(true|1)$/.test(t.value);
const graphOf = (t: Term | undefined) => (t?.type === 'uri' ? t.value : undefined);
const factId = (kind: string, t: WhyTriple, graph = '') => `${kind} ${tripleKey(t)} ${graph}`;

async function sourceFacts(ds: string, iri: string, signal: AbortSignal) {
  const items: WithdrawalItem[] = [];
  const gaps: Gap[] = [];
  const [facts, resting] = await Promise.all([
    api.select(ds, sourceFactsQuery(iri), { signal, send: FACT_LIMIT + 1 }),
    api.select(ds, restingFactsQuery(iri), { signal, send: FACT_LIMIT + 1 }),
  ]);
  for (const row of facts.slice(0, FACT_LIMIT)) {
    const triple = tripleOf(row);
    if (!triple) continue;
    const graph = graphOf(row.g);
    const reason = isTrue(row.supported)
      ? 'Another source supports it in this graph.'
      : isTrue(row.elsewhere)
        ? 'Another graph also states it.'
        : '';
    items.push({
      id: factId('fact', triple, graph),
      kind: 'fact',
      verdict: reason ? 'survives' : 'lost',
      reason: reason || 'Only this source supports it.',
      triple,
      graph,
    });
  }
  if (facts.length > FACT_LIMIT)
    gaps.push({
      verdict: 'unknown',
      count: null,
      reason: `Facts past the first ${fmtInt(FACT_LIMIT)} that cite the source were not examined.`,
    });
  for (const row of resting.slice(0, FACT_LIMIT)) {
    const triple = tripleOf(row);
    if (!triple) continue;
    const graph = graphOf(row.g);
    items.push({
      id: factId('resting', triple, graph),
      kind: 'fact',
      verdict: 'unknown',
      reason: 'It stays recorded, but it was derived from a fact that is withdrawn.',
      triple,
      graph,
    });
  }
  if (resting.length > FACT_LIMIT)
    gaps.push({
      verdict: 'unknown',
      count: null,
      reason: `Facts past the first ${fmtInt(FACT_LIMIT)} that rest on a withdrawn fact were not examined.`,
    });
  return { items, gaps };
}

/** Run `work` over `list`, a few at a time and in order of the list in the answer. */
async function pool<T, R>(list: readonly T[], work: (x: T) => Promise<R>): Promise<R[]> {
  const out: R[] = Array.from({ length: list.length });
  let next = 0;
  const lane = async () => {
    while (next < list.length) {
      const i = next++;
      out[i] = await work(list[i]);
    }
  };
  await Promise.all(Array.from({ length: Math.min(EXPLAIN_AT_ONCE, list.length) }, lane));
  return out;
}

/** The inferences that share a term with a deleted quad, or all of them when few exist. */
export function candidatesQuery(seeds: readonly string[] | null): string {
  const read = `GRAPH <${INFERRED}> { ?s ?p ?o }`;
  const by = (v: string) => `{ VALUES ?${v} { ${seeds?.join(' ')} } ${read} }`;
  const body = seeds ? `${by('s')} UNION ${by('o')}` : read;
  return `SELECT DISTINCT ?s ?p ?o
WHERE {
  ${body}
}
LIMIT ${INFERENCE_LIMIT}`;
}

type Deleted = { subject: string; object: string };

async function inferences(
  ds: string,
  total: number,
  deleted: readonly Deleted[],
  diff: api.EntailmentDiff | null,
  touches: InferenceEvidence['touches'],
  signal: AbortSignal,
) {
  const items: WithdrawalItem[] = [];
  const gaps: Gap[] = [];
  const lost = (diff?.sample.removed ?? []).map(([s, p, o]): WhyTriple => ({ s, p, o }));
  const evidence: InferenceEvidence = {
    removed: new Set(lost.map(tripleKey)),
    complete: !!diff && lost.length === diff.removed,
    touches,
  };
  const push = (triple: WhyTriple, judged: Judgement) =>
    items.push({ id: factId('inference', triple), kind: 'inference', triple, ...judged });
  for (const triple of lost)
    push(triple, { verdict: 'lost', reason: 'No derivation is left without the target.' });
  if (diff && diff.removed > lost.length)
    gaps.push({
      verdict: 'lost',
      count: diff.removed - lost.length,
      reason: 'The server counted these lost inferences but did not list them.',
    });

  const examined = new Set(evidence.removed);
  try {
    const seeds = [...new Set(deleted.flatMap((q) => [q.subject, q.object]))]
      .filter((t) => /^<[^\s<>"{}|^`\\]+>$/.test(t))
      .slice(0, SEED_LIMIT);
    const rows =
      total > INFERENCE_LIMIT && !seeds.length
        ? []
        : await api.select(ds, candidatesQuery(total > INFERENCE_LIMIT ? seeds : null), {
            signal,
            send: INFERENCE_LIMIT,
          });
    const triples = rows
      .map(tripleOf)
      .filter((t): t is WhyTriple => !!t && !evidence.removed.has(tripleKey(t)));
    const reasons = await pool(triples, (t) =>
      explainTriple(ds, t, { source: 'materialized', maxTrees: EXPLAIN_TREES, signal }),
    );
    triples.forEach((triple, i) => {
      examined.add(tripleKey(triple));
      const judged = judgeInference(triple, reasons[i], evidence);
      if (judged) push(triple, judged);
    });
  } catch (e) {
    if (isAbort(e) || failureOf(e).state === 'stale') throw e;
    gaps.push({
      verdict: 'unknown',
      count: null,
      reason: `The related inferences could not be read. ${api.errorMessage(e)}`,
    });
  }
  const rest = Math.max(0, total - examined.size);
  if (rest)
    gaps.push({
      verdict: 'unknown',
      count: rest,
      reason: !diff
        ? 'These inferences were not examined.'
        : evidence.complete
          ? 'These inferences were not examined for use of the target. None is in the list of lost inferences.'
          : 'These inferences were not examined. They include the lost ones that are not listed.',
    });
  return { items, gaps };
}

type ClaimWithdrawal = {
  commit: number;
  committed: boolean;
  branchId: string;
  withdrawals: { target: string; existing: boolean }[];
  changed: { supportsEnded: string[]; removed: { output: string; triple: string }[] };
  dryRun?: { wouldCommit: boolean; inserted: number; deleted: number; error: string | null };
};
type Dependents = {
  commit: number;
  dependents: { assessment: string; graph: string; depth: number }[];
  reports: { report: string; graph: string; depth: number }[];
};

const post = <T>(path: string, body: unknown, signal?: AbortSignal) =>
  api.json<T>(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
    signal,
  });

function withdrawClaim(
  ds: string,
  write: Extract<Withdrawal, { via: 'claim' }>,
  head: number,
  extra: { dryRun: true } | { idempotencyKey: string },
  signal?: AbortSignal,
) {
  return post<ClaimWithdrawal>(
    `/${enc(ds)}/claims/withdraw`,
    {
      withdrawals: [{ key: 'claim', target: write.iri, targetDigest: write.digest }],
      ifHead: head,
      ...extra,
    },
    signal,
  );
}

async function resolveClaim(ds: string, iri: string, signal: AbortSignal): Promise<string> {
  const { resolved } = await post<{ resolved: { record?: { recordDigest: string | null } }[] }>(
    `/${enc(ds)}/claims/resolve`,
    { references: [{ key: 'claim', record: { iri, kinds: ['Claim'] } }] },
    signal,
  );
  const digest = resolved?.[0]?.record?.recordDigest;
  if (!digest) throw new Error('The claim has no record digest, so it cannot be withdrawn.');
  return digest;
}

async function claimDependents(
  ds: string,
  changedRecords: string[],
  head: number,
  signal: AbortSignal,
): Promise<{ items: WithdrawalItem[]; gaps: Gap[] }> {
  try {
    const found = await post<Dependents>(
      `/${enc(ds)}/claims/dependents`,
      { changed: changedRecords, transitive: true },
      signal,
    );
    if (found.commit !== head) throw new Error(changed);
    const item = (kind: ItemKind, name: string, graph: string, depth: number) => ({
      id: `${kind} ${name}`,
      kind,
      name,
      graph,
      verdict: 'unknown' as const,
      reason: depth
        ? 'It used a result that depends on the claim. Its conclusion needs review.'
        : 'It used the claim. Its conclusion needs review.',
    });
    return {
      items: [
        ...found.dependents.map((d) => item('assessment', d.assessment, d.graph, d.depth)),
        ...found.reports.map((r) => item('report', r.report, r.graph, r.depth)),
      ],
      gaps: [],
    };
  } catch (e) {
    if (isAbort(e) || failureOf(e).state === 'stale') throw e;
    return {
      items: [],
      gaps: [
        {
          verdict: 'unknown',
          count: null,
          reason: `Dependent assessments and reports could not be read. ${api.errorMessage(e)}`,
        },
      ],
    };
  }
}

// --- the preview --------------------------------------------------------------------

/** Statuses with which a server refuses the entailment comparison but may take the write. */
const ANALYSIS_REFUSED = new Set([400, 408, 422, 501, 503, 507]);

async function dryRun(
  ds: string,
  update: string,
  revision: Revision,
  compare: boolean,
  signal: AbortSignal,
): Promise<{ report: WritePreview; canApply: boolean; refused?: string }> {
  const run = (entailments: boolean) =>
    previewUpdate(ds, update, revision, CHANGE_LIMIT, signal, undefined, undefined, entailments);
  if (!compare) return run(false);
  try {
    return await run(true);
  } catch (e) {
    if (!(e instanceof api.ApiError) || !ANALYSIS_REFUSED.has(e.status)) throw e;
    return { ...(await run(false)), refused: api.errorMessage(e) };
  }
}

/** Preview a withdrawal at the head of `ds`. It writes nothing. */
export async function previewWithdrawal(
  ds: string,
  target: WithdrawalTarget,
  signal: AbortSignal,
): Promise<WithdrawalPreview> {
  const { name } = splitTarget(ds);
  const revision = listedRevision(ds, await api.branches(name, signal));
  const status = await api.reasonStatus(ds);
  signal.throwIfAborted();
  if (status && status.head !== revision.commit) throw new Error(changed);

  const out: WithdrawalPreview = {
    target,
    revision,
    write: { via: 'update', update: '' },
    removed: 0,
    recorded: 0,
    items: [],
    gaps: [],
    notes: [],
    queries: [],
    materialized: !!status,
    canApply: false,
    blocked: '',
  };
  const add = (part: { items: WithdrawalItem[]; gaps: Gap[] }) => {
    out.items.push(...part.items);
    out.gaps.push(...part.gaps);
  };

  let deleted: Deleted[] = [];
  let touches: InferenceEvidence['touches'] = () => false;
  let diff: api.EntailmentDiff | null = null;
  let writes: boolean;
  if (target.kind === 'claim') {
    const write = {
      via: 'claim' as const,
      iri: target.iri,
      digest: await resolveClaim(ds, target.iri, signal),
      key: crypto.randomUUID(),
    };
    out.write = write;
    const found = await withdrawClaim(ds, write, revision.commit, { dryRun: true }, signal);
    if (found.commit !== revision.commit || found.branchId !== revision.branchId)
      throw new Error(changed);
    if (found.committed || !found.dryRun)
      throw new Error('The server did not return a consistent withdrawal preview.');
    out.removed = found.dryRun.deleted;
    out.recorded = found.dryRun.inserted;
    writes = found.dryRun.wouldCommit;
    out.canApply = writes;
    if (found.withdrawals.some((w) => w.existing)) out.blocked = 'This claim is already withdrawn.';
    else if (!writes) out.blocked = found.dryRun.error ?? 'The withdrawal would change nothing.';
    const gone = new Set<string>();
    for (const { output, triple: text } of found.changed.removed) {
      const triple = parseTriple(text);
      if (!triple) {
        out.gaps.push({
          verdict: 'lost',
          count: 1,
          reason: `A projected triple of ${output} is removed: ${text}`,
        });
        continue;
      }
      gone.add(`${tripleKey(triple)} ${output}`);
      out.items.push({
        id: factId('fact', triple, output),
        kind: 'fact',
        verdict: 'lost',
        reason: 'No other accepted claim supports this projected triple.',
        triple,
        graph: output,
      });
      deleted.push({ subject: patchTerm(triple.s), object: patchTerm(triple.o) });
    }
    touches = (leaf) => gone.has(`${tripleKey(leaf.triple)} ${leaf.graph}`);
    const kept = found.changed.supportsEnded.length - found.changed.removed.length;
    if (kept > 0)
      out.notes.push(
        `${fmtInt(kept)} ended support${kept === 1 ? '' : 's'} removed no projected triple, because another accepted claim still supports it.`,
      );
    if (writes)
      add(
        await claimDependents(
          ds,
          [target.iri, ...found.changed.supportsEnded].slice(0, 1000),
          revision.commit,
          signal,
        ),
      );
  } else {
    const update = withdrawalUpdate(target, {
      activity: `urn:uuid:${crypto.randomUUID()}`,
      at: new Date().toISOString(),
    });
    out.write = { via: 'update', update };
    const { report, canApply, refused } = await dryRun(ds, update, revision, !!status, signal);
    writes = report.wouldCommit;
    out.canApply = canApply;
    out.removed = writes ? (report.commit?.deleted ?? 0) : 0;
    out.recorded = writes ? (report.commit?.inserted ?? 0) : 0;
    if (!writes)
      out.blocked =
        target.kind === 'graph'
          ? 'This graph holds no quads, so there is nothing to withdraw.'
          : 'No current fact cites this source, so there is nothing to withdraw.';
    else if (report.outcome !== 'commit')
      out.blocked = report.error ?? 'The server would refuse this withdrawal.';
    else if (!canApply) out.blocked = 'This server cannot apply a reviewed update.';
    diff = report.entailments ?? null;
    const quads = (report.changes?.quads ?? []).filter((q) => q.op === '-');
    deleted = quads;
    const gone = new Set(quads.map((q) => `${q.subject} ${q.predicate} ${q.object} ${q.graph}`));
    touches = (leaf) =>
      target.kind === 'graph'
        ? leaf.graph === target.iri
        : gone.has(
            `${[leaf.triple.s, leaf.triple.p, leaf.triple.o].map(patchTerm).join(' ')} ${
              leaf.graph && leaf.graph !== 'default' ? iriRef(leaf.graph) : null
            }`,
          );
    if (status && writes && !diff)
      out.notes.push(
        `The server did not compare the inferences before and after the withdrawal. ${
          refused ?? report.entailmentsUnavailable ?? ''
        }`.trim(),
      );
    if (diff?.newFindings.length)
      out.notes.push(
        `The withdrawal adds ${fmtInt(diff.newFindings.length)} consistency finding${diff.newFindings.length === 1 ? '' : 's'}.`,
      );
    if (diff) out.notes.push(...diff.warnings);
    if (target.kind === 'source') add(await sourceFacts(ds, target.iri, signal));
  }

  if (writes && status?.inferred && (target.kind !== 'claim' || deleted.length))
    add(await inferences(ds, status.inferred, deleted, diff, touches, signal));
  if (!status) out.notes.push('No inferences are recorded for this dataset.');

  if (writes) {
    try {
      out.queries = (await api.storedQueries(name, signal)).filter((q) => q.kind !== 'UPDATE');
      for (const q of out.queries)
        out.items.push({
          id: `answer ${q.name}`,
          kind: 'answer',
          name: q.name,
          verdict: 'unknown',
          reason: 'Not compared. The comparison needs a draft branch.',
        });
    } catch (e) {
      if (isAbort(e)) throw e;
      out.gaps.push({
        verdict: 'unknown',
        count: null,
        reason: `Registered answers could not be read. ${api.errorMessage(e)}`,
      });
    }
  }
  // Every read above was of the head, so together they describe one state only if it stood.
  await headStands(ds, revision, signal);
  return out;
}

async function headStands(ds: string, revision: Revision, signal: AbortSignal) {
  const head = listedRevision(ds, await api.branches(splitTarget(ds).name, signal));
  signal.throwIfAborted();
  if (!sameRevision(head, revision)) throw new Error(changed);
}

/** Whether the head a preview describes is still the head. */
export async function previewStands(ds: string, p: WithdrawalPreview, signal: AbortSignal) {
  return headStands(ds, p.revision, signal);
}

// --- registered answers -------------------------------------------------------------

async function compareAnswer(
  ds: string,
  draft: string,
  query: StoredQuery,
  p: WithdrawalPreview,
  signal: AbortSignal,
): Promise<WithdrawalItem> {
  const item = { id: `answer ${query.name}`, kind: 'answer' as const, name: query.name };
  const unknown = (reason: string) => ({ ...item, verdict: 'unknown' as const, reason });
  if (Object.keys(query.parameters ?? {}).length)
    return unknown('The query takes parameters, so it has no single answer to compare.');
  try {
    const { name } = splitTarget(ds);
    // A branch does not carry stored queries, so the draft runs the text.
    const text = (await api.storedQuery(name, query.name)).query;
    if (!text) return unknown('The text of the query is not readable.');
    const at = `commit:${p.revision.commit}`;
    const read = { send: ROW_LIMIT, signal };
    // The draft's materialized inferences are those of the state before the withdrawal, so
    // both sides derive at query time, and the registered answer checks that this agrees.
    const reasoning = p.materialized ? { reasoning: 'demand' as const } : {};
    const [registered, before, after] = await Promise.all([
      api.query(ds, text, { ...read, at }),
      api.query(ds, text, { ...read, ...reasoning, at, nocache: true }),
      api.query(draft, text, { ...read, ...reasoning, nocache: true }),
    ]);
    return { ...item, ...judgeAnswer(registered, before, after) };
  } catch (e) {
    if (isAbort(e)) throw e;
    return unknown(`The comparison failed. ${api.errorMessage(e)}`);
  }
}

/**
 * Run the registered queries on a draft branch that has the withdrawal, and judge each one.
 * The draft is a real branch, reported through `ondraft` as soon as it exists, and stays
 * after the comparison because a branch cannot be deleted conditionally on its identity.
 */
export async function compareAnswers(
  ds: string,
  p: WithdrawalPreview,
  signal: AbortSignal,
  ondraft: (branch: string) => void,
): Promise<WithdrawalPreview> {
  const { name, branch: source } = splitTarget(ds);
  await headStands(ds, p.revision, signal);
  const requested = `withdrawal-${crypto.randomUUID().slice(0, 13)}`;
  const branch = await api.createBranch(name, {
    name: requested,
    from: source,
    at: `commit:${p.revision.commit}`,
    note: `Withdrawal preview of ${p.target.iri}`,
  });
  ondraft(branch.name);
  if (
    !isRequestedDraft(branch, requested, source, p.revision.commit) ||
    branch.head !== p.revision.commit
  )
    throw new Error('The server returned an unexpected branch, so nothing was withdrawn on it.');
  signal.throwIfAborted();
  const draft = `${name}@${branch.name}`;
  await write(draft, p, { ...p.revision, branchId: branch.id });
  const judged = await pool(p.queries.slice(0, ANSWER_LIMIT), (q) =>
    compareAnswer(ds, draft, q, p, signal),
  );
  const byId = new Map(judged.map((i) => [i.id, i]));
  await headStands(ds, p.revision, signal);
  return {
    ...p,
    items: p.items.map((i) =>
      i.kind !== 'answer'
        ? i
        : (byId.get(i.id) ?? {
            ...i,
            reason: `Not compared. One comparison runs ${fmtInt(ANSWER_LIMIT)} queries.`,
          }),
    ),
    queries: [],
  };
}

// --- the confirmed write ------------------------------------------------------------

/** Publish the previewed withdrawal on `ds`, only while `revision` is its head. */
async function write(ds: string, p: WithdrawalPreview, revision: Revision): Promise<number> {
  if (p.write.via === 'update') {
    const res = await applyUpdate(ds, p.write.update, revision);
    const receipt = await confirmedReceipt(ds, revision, res);
    if (!receipt.committed) throw new Error('The withdrawal changed nothing.');
    return receipt.commit.seq;
  }
  // A draft and its source are different operations, so the key names the branch too.
  const done = await withdrawClaim(ds, p.write, revision.commit, {
    idempotencyKey: `${p.write.key}:${revision.branchId}`,
  });
  if (!done.committed || done.branchId !== revision.branchId)
    throw new Error('The server did not confirm the withdrawal.');
  return done.commit;
}

export type Applied =
  | { ok: true; commit: number }
  | { ok: false; failure: Failure; /** The write may have been published. */ uncertain: boolean };

/**
 * Confirm a preview. The head is read first for an early answer, and the server checks it
 * again as it publishes. Once the write is sent, only a refusal proves that nothing was
 * written, so any other failure is uncertain.
 */
export async function confirmWithdrawal(
  ds: string,
  p: WithdrawalPreview,
  signal: AbortSignal,
): Promise<Applied> {
  try {
    await headStands(ds, p.revision, signal);
  } catch (e) {
    if (isAbort(e)) throw e;
    return { ok: false, failure: failureOf(e), uncertain: false };
  }
  try {
    return { ok: true, commit: await write(ds, p, p.revision) };
  } catch (e) {
    const refused = e instanceof api.ApiError && e.status >= 400 && e.status < 500;
    return refused
      ? { ok: false, failure: failureOf(e), uncertain: false }
      : {
          ok: false,
          uncertain: true,
          failure: { state: 'unavailable', message: api.errorMessage(e) },
        };
  }
}
