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

export type WithdrawalPreview = {
  target: WithdrawalTarget;
  revision: Revision;
  /** The update that withdraws the target, or an empty string for a claim. */
  update: string;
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
PREFIX spk: <urn:x-sparkles:>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
`;

const iriRef = (value: string) => patchTerm({ type: 'uri', value });

/** The IRI of a citation without the RFC 5147 range of a passage. */
const passageBase = (v: string) => `REPLACE(STR(${v}), "#char=[0-9]+,[0-9]+$", "")`;
const passageEnd = (v: string, n: 1 | 2) =>
  `xsd:integer(REPLACE(STR(${v}), "^.*#char=([0-9]+),([0-9]+)$", "$${n}"))`;

/** The name that a query gives to the default graph. */
const DEFAULT = '<urn:x-arq:DefaultGraph>';
/** A pattern in one graph of the dataset, the default graph included. */
const anywhere = (pattern: string, id: string) => `
      { GRAPH ?${id}G { ${pattern} } } UNION { GRAPH ${DEFAULT} { ${pattern} } }`;

/**
 * Holds when `base` is a registered rendition and `cite` is that rendition or a passage
 * inside its recorded length. As for a recalled citation, the shape of an IRI alone proves
 * nothing: a source may itself have `#char=` in its name.
 */
const registered = (
  cite: string,
  base: string,
  id: string,
) => `{ ${anywhere(`${base} a spk:TextRendition ; spk:length ?${id}Len`, `${id}Meta`)} }
      FILTER(${cite} = ${base} || (${passageEnd(cite, 1)} < ${passageEnd(cite, 2)}
        && ${passageEnd(cite, 2)} <= xsd:integer(STR(?${id}Len))))`;
/** The source of a rendition, which either of the two records. */
const owns = (source: string, rendition: string, id: string) =>
  `{ ${anywhere(`${source} spk:rendition ${rendition}`, `${id}Has`)} UNION ${anywhere(
    `${rendition} prov:wasDerivedFrom ${source}`,
    `${id}From`,
  )} }`;

/** A reifier that cites `source`, a rendition of it, or a passage of one. */
const cites = (v: string, source: string) => `{ ?${v} prov:wasDerivedFrom ${source} } UNION {
      ${owns(source, `?${v}CiteR`, `${v}Cite`)}
      ?${v} prov:wasDerivedFrom ?${v}Cite .
      FILTER(${passageBase(`?${v}Cite`)} = STR(?${v}CiteR))
      ${registered(`?${v}Cite`, `?${v}CiteR`, `${v}Cite`)}
    }`;

/**
 * A reifier that cites `source` and nothing else that still stands. A fact it derives from is
 * not a second source, a source withdrawn earlier supports nothing, and a rendition or a
 * passage of one stands only while another source of that rendition does. A citation that is
 * no registered passage, or whose rendition names no source, stands for itself.
 */
const solely = (v: string, source: string) => `${cites(v, source)}
    FILTER NOT EXISTS {
      ?${v} prov:wasDerivedFrom ?${v}Alt .
      BIND(COALESCE(IRI(${passageBase(`?${v}Alt`)}), ?${v}Alt) AS ?${v}AltR)
      FILTER(?${v}Alt != ${source})
      FILTER NOT EXISTS { ?${v}Alt rdf:reifies ?${v}Fact }
      FILTER NOT EXISTS { GRAPH ?${v}AltG { ?${v}Alt prov:invalidatedAtTime ?${v}AltAt } }
      FILTER(
        !EXISTS {
          ${owns(`?${v}Doc`, `?${v}AltR`, `${v}Doc`)}
          ${registered(`?${v}Alt`, `?${v}AltR`, `${v}Alt`)}
        }
        || EXISTS {
          ${owns(`?${v}Own`, `?${v}AltR`, `${v}Own`)}
          FILTER(?${v}Own != ${source})
          FILTER NOT EXISTS { GRAPH ?${v}OwnAtG { ?${v}Own prov:invalidatedAtTime ?${v}OwnAt } }
        }
      )
    }`;
const live = (v: string) => `FILTER NOT EXISTS { ?${v} prov:wasInvalidatedBy ?${v}Done }`;
/** Another live reifier in the same graph that the withdrawal leaves alone. */
const otherSupport = (source: string) => `?k rdf:reifies <<( ?s ?p ?o )>> .
    ${live('k')}
    FILTER NOT EXISTS { ${solely('k', source)} }`;
/** A reifier derived from one that the withdrawal retires, along `path`. */
const rests = (v: string, source: string, path: string) => `?${v} ${path} ?${v}Base .
    GRAPH ?${v}BaseG {
      ?${v}Base rdf:reifies ?${v}BaseFact .
      ${solely(`${v}Base`, source)}
      ${live(`${v}Base`)}
    }`;
/**
 * A reifier whose derivation continues in a graph other than `graph`. A property path stays
 * in one graph, so where such a derivation ends is not known.
 */
const leaves = (v: string, graph: string) => `?${v} prov:wasDerivedFrom* ?${v}Via .
    { ${anywhere(`?${v}Via prov:wasDerivedFrom ?${v}Away`, `${v}Away`)} }
    FILTER(${
      graph === DEFAULT
        ? `BOUND(?${v}AwayG) && ?${v}AwayG != ${DEFAULT}`
        : `!BOUND(?${v}AwayG) || ?${v}AwayG != ${graph}`
    })
    { ${anywhere(`?${v}Away rdf:reifies ?${v}AwayFact`, `${v}AwayFact`)} }`;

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
  GRAPH ?g { ?r rdf:reifies ?fact . ${cites('r', source)} ${live('r')} }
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

/** Another copy of a fact, in the default graph or in a named graph that people write. */
const elsewhere = (graph: string, stands = '', inDefault = '') => `(
    EXISTS { GRAPH ${DEFAULT} { ?s ?p ?o } ${inDefault} }
    || EXISTS {
      GRAPH ?h { ?s ?p ?o }
      FILTER(?h != ${graph} && !STRSTARTS(STR(?h), "urn:x-sparkles:"))
      ${stands}
    }
  )`;

/** The facts of a graph, and whether a copy remains without the graph. */
export const graphFactsQuery = (iri: string) => `SELECT ?s ?p ?o ?elsewhere
WHERE {
  GRAPH ${iriRef(iri)} { ?s ?p ?o }
  BIND(${elsewhere(iriRef(iri))} AS ?elsewhere)
}
LIMIT ${FACT_LIMIT + 1}`;

/**
 * The current facts that cite a source, and what else supports each one. A copy in another
 * graph counts only when the withdrawal does not delete it too. `independent` tells whether
 * something that remains is known not to derive from a withdrawn fact. It is asked for each
 * fact, since the list of resting facts is cut.
 */
export function sourceFactsQuery(iri: string): string {
  const source = iriRef(iri);
  const stands = `FILTER(
        !EXISTS { GRAPH ?h { ?q rdf:reifies <<( ?s ?p ?o )>> . ${solely('q', source)} ${live('q')} } }
        || EXISTS { GRAPH ?h { ${otherSupport(source)} } }
      )`;
  // What ties a reifier `v` of `graph` to a withdrawn fact, or leaves that open. The update
  // keeps the default graph, so a fact there may still rest on the source alone.
  const ties = (v: string, graph: string) => [
    rests(v, source, 'prov:wasDerivedFrom+'),
    leaves(v, graph),
    ...(graph === DEFAULT
      ? [
          `?${v} prov:wasDerivedFrom* ?${v}Kept . ?${v}Kept rdf:reifies ?${v}KeptFact .
          ${solely(`${v}Kept`, source)} ${live(`${v}Kept`)}`,
        ]
      : []),
  ];
  const independent = (graph: string) =>
    `${otherSupport(source)} ${ties('k', graph)
      .map((tie) => `FILTER NOT EXISTS { ${tie} }`)
      .join('\n    ')}`;
  /** A copy in `graph` with no tie, or with support that has none. */
  const standsAlone = (graph: string) => `FILTER(
        (${ties('x', graph)
          .map(
            (tie) =>
              `!EXISTS { GRAPH ${graph} { ?x rdf:reifies <<( ?s ?p ?o )>> . ${live('x')} ${tie} } }`,
          )
          .join('\n        && ')})
        || EXISTS { GRAPH ${graph} { ${independent(graph)} } }
      )`;
  return `${PREFIXES}SELECT DISTINCT ?g ?s ?p ?o ?supported ?elsewhere ?independent
WHERE {
  GRAPH ?g {
    ?r rdf:reifies <<( ?s ?p ?o )>> .
    ${cites('r', source)}
    ${live('r')}
    ?s ?p ?o .
  }
  BIND(EXISTS { GRAPH ?g { ${otherSupport(source)} } } AS ?supported)
  BIND(${elsewhere('?g', stands)} AS ?elsewhere)
  BIND(EXISTS { GRAPH ?g { ${independent('?g')} } } || ${elsewhere('?g', `${stands} ${standsAlone('?h')}`, standsAlone(DEFAULT))} AS ?independent)
}
LIMIT ${FACT_LIMIT + 1}`;
}

/** The facts recorded as derived in one step from a fact that the withdrawal retires. */
export function restingFactsQuery(iri: string): string {
  const source = iriRef(iri);
  return `${PREFIXES}SELECT DISTINCT ?g ?s ?p ?o
WHERE {
  GRAPH ?g {
    ?d rdf:reifies <<( ?s ?p ?o )>> .
    ${live('d')}
    ?s ?p ?o .
    ${rests('d', source, 'prov:wasDerivedFrom')}
    FILTER NOT EXISTS { ${cites('d', source)} }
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
  /** Whether the withdrawal deletes an asserted leaf, or null when that is not known. */
  touches: (leaf: Derivation) => boolean | null;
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
  const used = nodes.some((tree) =>
    tree.some((n) => n.kind === 'asserted' && evidence.touches(n) !== false),
  );
  const independent = nodes.some((tree) =>
    tree.every(
      (n) =>
        !n.missing &&
        (n.kind === 'axiom' ||
          n.kind === 'derived' ||
          (n.kind === 'asserted' && evidence.touches(n) === false)),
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
    reason: 'No derivation was found that is known to avoid the target.',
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

/** Why a claim is only previewed. */
export const CLAIM_PREVIEW_ONLY =
  'This page only previews the withdrawal of a claim. The server cannot tie that write to the branch that was previewed.';

export const STALE =
  'The dataset changed after this preview was made. Preview the withdrawal again before confirming it.';

export function failureOf(e: unknown): Failure {
  const message = api.errorMessage(e);
  if (e instanceof AccessLost) return { state: 'unauthorized', message };
  if (e instanceof Error && e.message === changed) return { state: 'stale', message: STALE };
  if (e instanceof api.ApiError) {
    if (e.status === 401 || e.status === 403)
      return {
        state: 'unauthorized',
        message: `Previewing a withdrawal needs write permission. ${message}`,
      };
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

const unlisted = (count: number): Gap => ({
  verdict: 'unknown',
  count,
  reason: 'The withdrawal deletes these quads, but whether a copy remains was not examined.',
});

/** The facts a dropped graph states, of which the dry run counts `removed`. */
async function graphFacts(ds: string, iri: string, removed: number, signal: AbortSignal) {
  const rows = await api.select(ds, graphFactsQuery(iri), { signal, send: FACT_LIMIT + 1 });
  const items = rows.slice(0, FACT_LIMIT).flatMap((row): WithdrawalItem[] => {
    const triple = tripleOf(row);
    if (!triple) return [];
    const kept = isTrue(row.elsewhere);
    return [
      {
        id: factId('fact', triple, iri),
        kind: 'fact',
        verdict: kept ? 'survives' : 'lost',
        reason: kept ? 'A copy in another graph remains.' : 'No other graph states it.',
        triple,
        graph: iri,
      },
    ];
  });
  return { items, gaps: removed > items.length ? [unlisted(removed - items.length)] : [] };
}

async function sourceFacts(ds: string, iri: string, removed: number, signal: AbortSignal) {
  const items: WithdrawalItem[] = [];
  const gaps: Gap[] = [];
  const [facts, resting] = await Promise.all([
    api.select(ds, sourceFactsQuery(iri), { signal, send: FACT_LIMIT + 1 }),
    api.select(ds, restingFactsQuery(iri), { signal, send: FACT_LIMIT + 1 }),
  ]);
  const listed = new Set<string>();
  let deleted = 0;
  for (const row of facts.slice(0, FACT_LIMIT)) {
    const supported = isTrue(row.supported);
    if (!supported) deleted++;
    const triple = tripleOf(row);
    if (!triple) continue;
    const graph = graphOf(row.g);
    listed.add(`${tripleKey(triple)} ${graph}`);
    const [verdict, reason]: [Verdict, string] =
      !supported && !isTrue(row.elsewhere)
        ? ['lost', 'Only this source supports it.']
        : !isTrue(row.independent)
          ? ['unknown', 'It stays recorded, but what remains may derive from a withdrawn fact.']
          : supported
            ? ['survives', 'Another source supports it.']
            : ['survives', 'A copy in another graph remains.'];
    items.push({ id: factId('fact', triple, graph), kind: 'fact', verdict, reason, triple, graph });
  }
  if (removed > deleted) gaps.push(unlisted(removed - deleted));
  if (facts.length > FACT_LIMIT)
    gaps.push({
      verdict: 'unknown',
      count: null,
      reason: `Facts past the first ${fmtInt(FACT_LIMIT)} that cite the source were not examined.`,
    });
  for (const row of resting.slice(0, FACT_LIMIT)) {
    const triple = tripleOf(row);
    const graph = graphOf(row.g);
    if (!triple || listed.has(`${tripleKey(triple)} ${graph}`)) continue;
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
  { inferred: total, stale }: Pick<api.ReasoningStatus, 'inferred' | 'stale'>,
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
    complete: !!diff && !diff.sampleTruncated && lost.length === diff.removed,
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
      !total || (total > INFERENCE_LIMIT && !seeds.length)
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
  if (stale !== false)
    gaps.push({
      verdict: 'unknown',
      count: null,
      reason:
        'The recorded inferences are not current, so others may depend on the target without being recorded.',
    });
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

/** Preview a claim withdrawal. Its route has no precondition on the branch identity. */
const claimPreview = (ds: string, iri: string, digest: string, head: number, signal: AbortSignal) =>
  post<ClaimWithdrawal>(
    `/api/v1/datasets/${enc(ds)}/claims/withdraw`,
    {
      withdrawals: [{ key: 'claim', target: iri, targetDigest: digest }],
      ifHead: head,
      dryRun: true,
    },
    signal,
  );

async function resolveClaim(ds: string, iri: string, signal: AbortSignal): Promise<string> {
  const { resolved } = await post<{ resolved: { record?: { recordDigest: string | null } }[] }>(
    `/api/v1/datasets/${enc(ds)}/claims/resolve`,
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
      `/api/v1/datasets/${enc(ds)}/claims/dependents`,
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
    update: '',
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
  let touches: InferenceEvidence['touches'] = () => null;
  let diff: api.EntailmentDiff | null = null;
  let writes: boolean;
  let unread = false;
  if (target.kind === 'claim') {
    const digest = await resolveClaim(ds, target.iri, signal);
    const found = await claimPreview(ds, target.iri, digest, revision.commit, signal);
    if (found.commit !== revision.commit || found.branchId !== revision.branchId)
      throw new Error(changed);
    if (found.committed || !found.dryRun)
      throw new Error('The server did not return a consistent withdrawal preview.');
    out.removed = found.dryRun.deleted;
    out.recorded = found.dryRun.inserted;
    writes = found.dryRun.wouldCommit;
    if (found.withdrawals.some((w) => w.existing)) out.blocked = 'This claim is already withdrawn.';
    else if (!writes) out.blocked = found.dryRun.error ?? 'The withdrawal would change nothing.';
    else out.blocked = CLAIM_PREVIEW_ONLY;
    const gone = new Set<string>();
    for (const { output, triple: text } of found.changed.removed) {
      const triple = parseTriple(text);
      if (!triple) {
        unread = true;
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
    touches = (leaf) =>
      gone.has(`${tripleKey(leaf.triple)} ${leaf.graph}`) || (unread || !leaf.graph ? null : false);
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
    out.update = update;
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
    const listed = !!report.changes && !report.changes.truncated;
    touches = (leaf) => {
      if (!leaf.graph) return null;
      if (target.kind === 'graph') return leaf.graph === target.iri;
      const terms = [leaf.triple.s, leaf.triple.p, leaf.triple.o].map(patchTerm).join(' ');
      const graph = leaf.graph === 'default' ? null : iriRef(leaf.graph);
      // A cut list of deletions proves that a premise goes, and never that it stays.
      return gone.has(`${terms} ${graph}`) || (listed ? false : null);
    };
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
    if (target.kind === 'source') add(await sourceFacts(ds, target.iri, out.removed, signal));
    else if (writes) add(await graphFacts(ds, target.iri, out.removed, signal));
  }

  if (
    writes &&
    status &&
    (status.inferred || diff?.removed || status.stale !== false) &&
    (target.kind !== 'claim' || deleted.length || unread)
  )
    add(await inferences(ds, status, deleted, diff, touches, signal));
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
          reason: out.canApply
            ? 'Not compared. The comparison needs a draft branch.'
            : 'Not compared. This withdrawal cannot be written to a draft branch.',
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

async function headStands(ds: string, revision: Revision, signal: AbortSignal, check?: () => void) {
  const listed = await api.branches(splitTarget(ds).name, signal, undefined, check);
  const head = listedRevision(ds, listed);
  signal.throwIfAborted();
  if (!sameRevision(head, revision)) throw new Error(changed);
}

/** Whether the head a preview describes is still the head. */
export async function previewStands(ds: string, p: WithdrawalPreview, signal: AbortSignal) {
  return headStands(ds, p.revision, signal);
}

/** The caller's access ended before a request, which was then not sent. */
class AccessLost extends Error {}

export const COMPARISON_ENDED =
  'The caller or their access changed, so the comparison ended. A draft branch may remain.';

/**
 * The last check of a request, right before it is sent: the run behind it still stands, and
 * the caller may still make it. A write is not aborted once it is sent.
 */
const gate = (signal: AbortSignal, may: () => boolean, message: string) => () => {
  signal.throwIfAborted();
  if (!may()) throw new AccessLost(message);
};

// --- registered answers -------------------------------------------------------------

/** Read one exact state, or fail when the server does not confirm that it did. */
async function pinned(
  ds: string,
  text: string,
  { branchId, commit }: Revision,
  opts: api.QueryOptions,
): Promise<SparklesResult> {
  const { result, identityConflict } = await api.queryWithReplay(ds, text, {
    ...opts,
    at: `commit:${commit}`,
  });
  if (identityConflict || result.meta.commit !== commit || result.meta.datasetId !== branchId)
    throw new Error('The server did not confirm which state it read.');
  if (result.inferences) throw new Error('The answer used inferences that are out of date.');
  return result;
}

const sameVersion = (a: StoredQuery, b: StoredQuery | undefined) =>
  !!a.version?.digest &&
  a.version.digest === b?.version?.digest &&
  a.version.version === b.version.version;
const QUERY_CHANGED = 'The stored query changed during the comparison.';

async function compareAnswer(
  ds: string,
  draft: string,
  at: Revision,
  query: StoredQuery,
  p: WithdrawalPreview,
  signal: AbortSignal,
  check: () => void,
): Promise<WithdrawalItem> {
  const item = { id: `answer ${query.name}`, kind: 'answer' as const, name: query.name };
  const unknown = (reason: string) => ({ ...item, verdict: 'unknown' as const, reason });
  if (Object.keys(query.parameters ?? {}).length)
    return unknown('The query takes parameters, so it has no single answer to compare.');
  try {
    // A branch does not carry stored queries, so the draft runs the text.
    const definition = await api.storedQuery(splitTarget(ds).name, query.name, {
      signal,
      beforeSend: check,
    });
    if (!sameVersion(query, definition)) return unknown(QUERY_CHANGED);
    const text = definition.query;
    if (!text) return unknown('The text of the query is not readable.');
    const read = { send: ROW_LIMIT, signal, beforeSend: check };
    // The draft's materialized inferences are those of the state before the withdrawal, so
    // both sides derive at query time, and the registered answer checks that this agrees.
    const derive = {
      ...read,
      ...(p.materialized ? { reasoning: 'demand' as const } : {}),
      nocache: true,
    };
    const [registered, before, after] = await Promise.all([
      pinned(ds, text, p.revision, read),
      pinned(ds, text, p.revision, derive),
      pinned(draft, text, at, derive),
    ]);
    return { ...item, ...judgeAnswer(registered, before, after) };
  } catch (e) {
    if (isAbort(e) || e instanceof AccessLost) throw e;
    return unknown(`The comparison failed. ${api.errorMessage(e)}`);
  }
}

/**
 * Run the registered queries on a draft branch that has the withdrawal, and judge each one.
 * Every read names the commit it is of, and the draft and the queries are identified again
 * after the last one. The draft is a real branch, reported through `ondraft` as soon as it
 * exists, even after `signal` aborts, and stays after the comparison because a branch cannot
 * be deleted conditionally on its identity. `may` is asked again as each request is sent, since the caller's access
 * can end before that, and the caller of this function asks once more before it shows the
 * result. Aborting `signal` stops every later request too, and a write that was already sent
 * then has no answer here.
 */
export async function compareAnswers(
  ds: string,
  p: WithdrawalPreview,
  signal: AbortSignal,
  may: () => boolean,
  ondraft: (branch: string) => void,
): Promise<WithdrawalPreview> {
  if (!p.canApply) throw new Error('This withdrawal cannot be written to a draft branch.');
  const { name, branch: source } = splitTarget(ds);
  const check = gate(signal, may, COMPARISON_ENDED);
  await headStands(ds, p.revision, signal, check);
  const requested = `withdrawal-${crypto.randomUUID().slice(0, 13)}`;
  const branch = await api.createBranch(
    name,
    {
      name: requested,
      from: source,
      at: `commit:${p.revision.commit}`,
      note: `Withdrawal preview of ${p.target.iri}`,
    },
    check,
  );
  // the branch exists now, even when the comparison ended while it was created
  ondraft(branch.name);
  signal.throwIfAborted();
  if (
    !isRequestedDraft(branch, requested, source, p.revision.commit) ||
    branch.head !== p.revision.commit
  )
    throw new Error('The server returned an unexpected branch, so nothing was withdrawn on it.');
  const draft = `${name}@${branch.name}`;
  const created = { ...p.revision, branchId: branch.id };
  const at = { ...created, commit: await write(draft, p, created, check) };
  const judged = await pool(p.queries.slice(0, ANSWER_LIMIT), (q) =>
    compareAnswer(ds, draft, at, q, p, signal, check),
  );
  const [branches, definitions] = await Promise.all([
    api.branches(name, signal, undefined, check),
    api.storedQueries(name, signal, check),
  ]);
  signal.throwIfAborted();
  if (!sameRevision(listedRevision(ds, branches), p.revision)) throw new Error(changed);
  if (!branches?.branches.some((b) => b.name === branch.name && b.id === branch.id))
    throw new Error('The draft branch was removed or replaced during the comparison.');
  const now = new Map(definitions.map((q) => [q.name, q]));
  const byId = new Map(
    judged.map((i, n): [string, WithdrawalItem] => {
      const q = p.queries[n];
      return [
        i.id,
        i.verdict === 'unknown' || sameVersion(q, now.get(q.name))
          ? i
          : { id: i.id, kind: i.kind, name: i.name, verdict: 'unknown', reason: QUERY_CHANGED },
      ];
    }),
  );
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
async function write(
  ds: string,
  p: WithdrawalPreview,
  revision: Revision,
  check: () => void,
): Promise<number> {
  if (!p.update) throw new Error(CLAIM_PREVIEW_ONLY);
  const res = await applyUpdate(ds, p.update, revision, undefined, undefined, check);
  const receipt = await confirmedReceipt(ds, revision, res);
  if (!receipt.committed) throw new Error('The withdrawal changed nothing.');
  return receipt.commit.seq;
}

export type Applied =
  | { ok: true; commit: number }
  | { ok: false; failure: Failure; /** The write may have been published. */ uncertain: boolean };

/**
 * Confirm a preview. The head is read first for an early answer, and the server checks it
 * again as it publishes. Once the write is sent, only a refusal proves that nothing was
 * written, so any other failure is uncertain. `may` is asked again as the write is sent,
 * since the caller's access can end before that. An aborted `signal` stops a write that was
 * not sent.
 */
export async function confirmWithdrawal(
  ds: string,
  p: WithdrawalPreview,
  signal: AbortSignal,
  may: () => boolean,
): Promise<Applied> {
  if (!p.update)
    return {
      ok: false,
      uncertain: false,
      failure: { state: 'unsupported', message: CLAIM_PREVIEW_ONLY },
    };
  const check = gate(signal, may, 'Your access changed, so the withdrawal was not written.');
  try {
    await headStands(ds, p.revision, signal);
    check();
  } catch (e) {
    if (isAbort(e)) throw e;
    return { ok: false, failure: failureOf(e), uncertain: false };
  }
  try {
    return { ok: true, commit: await write(ds, p, p.revision, check) };
  } catch (e) {
    if (signal.aborted && isAbort(e)) throw e;
    const refused =
      e instanceof AccessLost || (e instanceof api.ApiError && e.status >= 400 && e.status < 500);
    return refused
      ? { ok: false, failure: failureOf(e), uncertain: false }
      : {
          ok: false,
          uncertain: true,
          failure: { state: 'unavailable', message: api.errorMessage(e) },
        };
  }
}
