// What a pending write would change, as the consequence drawer shows it: the facts, the
// inferences, the shape results and the answers of one write preview (docs/API.md
// #write-previews). Each part has a state of its own, and only `ready` may be read as
// complete, so a preview that failed, moved or was cut never reads as "no consequences".
// No Svelte here.
import {
  ApiError,
  errorMessage,
  type Branch,
  type DiffQuad,
  type EntailmentDiff,
  type GuardReport,
  type ReasonInputs,
  type SupportFact,
  type Term,
  type ValidationBaseline,
  type WriteValidation,
} from './api';
import { namedGraphs } from './explanation-program';
import { fmtInt } from './format';
import { parseTermText } from './forms';
import type { GateVerdict } from './merge-gate';
import { termKey } from './rdf';
import { OWL_NOTHING } from './ontology';
import { RDFS_SUBCLASS_OF } from './reasoning-ux';
import { walk, type Derivation, type WhyNotExplanation, type WhyTriple } from './why';

export type SectionState =
  | 'loading'
  | 'ready'
  | 'stale'
  | 'incomplete'
  | 'unavailable'
  | 'unauthorized'
  | 'unsupported';

/** One part of the preview. Its data can be shown in any state that has it. */
export type Section<T> = { state: SectionState; data: T | null; message: string | null };

export type Failure = {
  state: 'stale' | 'unavailable' | 'unauthorized' | 'unsupported';
  message: string;
};

/** The members of a dry run's answer the drawer reads, whichever route gave it. */
export type ConsequenceReport = {
  outcome: string;
  /** The commit the write ran against. */
  head: number;
  changes?: { total: number; truncated: boolean; quads: DiffQuad[] };
  validation?: GuardReport;
  entailments?: EntailmentDiff | null;
  entailmentsUnavailable?: string;
};

/** A read of a preview: in flight, answered or failed. */
export type PreviewRead = {
  busy: boolean;
  report: ConsequenceReport | null;
  failure?: Failure | null;
};

export type ConsequenceInput = {
  facts: PreviewRead;
  /** The read that asked for entailments, which can be the same one. */
  inferences: PreviewRead & { requested: boolean };
  gate?: GateVerdict | null;
  /** The refusal that this preview overrides. */
  overridden?: GateVerdict | null;
  /** Why the previewed write is not the final one, such as conflicts without a choice. */
  provisional?: string | null;
};

/** What the drawer learns about the target by itself. */
export type TargetFacts = {
  /** Why the preview no longer describes the target. */
  moved?: string | null;
  /** The target's guard: null when it has none, undefined while that is unknown. */
  validation?: WriteValidation | null;
};

export type Facts = {
  added: DiffQuad[];
  removed: DiffQuad[];
  total: number;
  /** Whether `removed` holds every removal of the write. */
  removalsComplete: boolean;
};

export type ShapeDelta = {
  report: GuardReport;
  /** Whether the state after the write has no blocking result, or null when unchecked. */
  conforms: boolean | null;
  /** Blocking results before and after the write, and the ones it adds and removes. */
  before: number | null;
  after: number | null;
  introduced: number | null;
  resolved: number | null;
};

export type Impact = {
  gate: GateVerdict | null;
  /** The refusal that this preview overrides. */
  overridden: GateVerdict | null;
  /** The facts the write removes, or null when the preview does not list them. */
  removed: DiffQuad[] | null;
  removalsComplete: boolean;
};

export type Consequences = {
  outcome: string | null;
  head: number | null;
  facts: Section<Facts>;
  inferences: Section<EntailmentDiff>;
  shapes: Section<ShapeDelta[]>;
  impact: Section<Impact>;
};

export const STATE_LABELS: Record<SectionState, string> = {
  loading: 'Loading',
  ready: 'Complete',
  stale: 'Out of date',
  incomplete: 'Incomplete',
  unavailable: 'Not available',
  unauthorized: 'No access',
  unsupported: 'Not supported',
};

const OUTCOMES: Record<string, string> = {
  commit: 'The write would commit.',
  'no-change': 'The write would change nothing.',
  rejected: 'Write-time validation would refuse the write.',
  'precondition-failed': 'The target changed, so the write would be refused.',
  'storage-refused': 'The storage limit would refuse the write.',
};

export const outcomeText = (outcome: string) => OUTCOMES[outcome] ?? `Outcome: ${outcome}.`;

const MOVED = 'The target changed after this preview was made.';

/** Why a preview read failed, as a state. */
export function failureOf(e: unknown): Failure {
  const message = errorMessage(e);
  if (e instanceof ApiError) {
    if (e.status === 401 || e.status === 403) return { state: 'unauthorized', message };
    if (e.status === 412 || e.code === 'head-moved') return { state: 'stale', message };
    if (e.status === 405 || e.status === 501 || (e.status === 404 && !e.code))
      return { state: 'unsupported', message };
  }
  return { state: 'unavailable', message };
}

/** A branch head a preview read, with the branch's identity when it is known. */
export type ReadHead = { branch: string; seq: number; id?: string };

/**
 * Why the branches' heads no longer match the ones a preview read, or null. `branches` must
 * be a list that was requested after the preview answered, since any other head than the
 * preview's then means that the branch moved or was replaced.
 */
export function movedHeads(
  branches: Pick<Branch, 'name' | 'head' | 'id'>[],
  heads: ReadHead[],
): string | null {
  for (const h of heads) {
    const now = branches.find((b) => b.name === h.branch);
    if (!now) return `The branch ${h.branch} no longer exists.`;
    if (now.head < h.seq || (h.id !== undefined && now.id !== h.id))
      return `The branch ${h.branch} was replaced after this preview read it at commit ${h.seq}.`;
    if (now.head > h.seq)
      return `${h.branch} is at commit ${now.head} now. This preview read commit ${h.seq}.`;
  }
  return null;
}

const none = <T>(
  state: SectionState,
  message: string | null,
  data: T | null = null,
): Section<T> => ({
  state,
  data,
  message,
});

const join = (...parts: (string | false | null | undefined)[]) =>
  parts.filter(Boolean).join(' ') || null;

const sentence = (s: string) => {
  const t = s.trim();
  return t ? t[0].toUpperCase() + t.slice(1) + (/[.!?]$/.test(t) ? '' : '.') : '';
};

/** The section of a read that gave no report, or null when there is one to read. */
function unread<T>(read: PreviewRead): Section<T> | null {
  if (read.busy) return none('loading', null);
  if (read.failure) return none(read.failure.state, sentence(read.failure.message));
  if (!read.report) return none('unavailable', 'There is no preview to read.');
  return null;
}

/** A report that no longer describes the target keeps its data under a warning. */
function dated<T>(s: Section<T>, moved: string | null): Section<T> {
  return moved && ['ready', 'incomplete', 'unavailable'].includes(s.state)
    ? { ...s, state: 'stale', message: join(moved, s.message) }
    : s;
}

function factsOf(input: ConsequenceInput): Section<Facts> {
  const missing = unread<Facts>(input.facts);
  if (missing) return missing;
  const { changes, outcome } = input.facts.report!;
  if (!changes)
    return outcome === 'no-change'
      ? none('ready', null, { added: [], removed: [], total: 0, removalsComplete: true })
      : none('unavailable', 'The server did not supply a change list.');
  const added = changes.quads.filter((q) => q.op === '+');
  const removed = changes.quads.filter((q) => q.op === '-');
  const cut = changes.truncated || changes.total > changes.quads.length;
  return none(
    cut || input.provisional ? 'incomplete' : 'ready',
    join(
      cut &&
        `The preview lists ${fmtInt(changes.quads.length)} of ${fmtInt(changes.total)} changes.`,
      input.provisional,
    ),
    // the server lists every removal before the first addition
    { added, removed, total: changes.total, removalsComplete: !cut || added.length > 0 },
  );
}

function inferencesOf(input: ConsequenceInput): Section<EntailmentDiff> {
  const read = input.inferences;
  if (!read.requested)
    return none('unavailable', 'Inference changes have not been computed for this preview.');
  const missing = unread<EntailmentDiff>(read);
  if (missing) return missing;
  const { entailments: diff, entailmentsUnavailable: reason } = read.report!;
  if (!diff)
    return reason || diff === null
      ? none('unavailable', sentence(reason ?? 'The server could not compare the inferences.'))
      : none('unsupported', 'The server returned no inference comparison for this write.');
  const listed = diff.sample.added.length + diff.sample.removed.length;
  const cut = diff.sampleTruncated || listed < diff.added + diff.removed;
  return none(
    cut || !diff.findingsComplete || input.provisional ? 'incomplete' : 'ready',
    join(
      cut &&
        `The preview lists ${fmtInt(diff.sample.added.length)} of ${fmtInt(diff.added)} gained and ${fmtInt(diff.sample.removed.length)} of ${fmtInt(diff.removed)} lost inferences. The tables by predicate and class count every one.`,
      !diff.findingsComplete && 'The check for new inconsistencies did not finish.',
      input.provisional,
    ),
    diff,
  );
}

function baselineOf(
  v: WriteValidation | null | undefined,
  language: string | undefined,
  head: number,
): ValidationBaseline | null {
  if (!v) return null;
  const status =
    v.language === 'combined'
      ? v.status.guards.find((g) => g.language === language)?.status
      : v.status;
  const b = status?.baseline;
  return b && b.commit === head && b.conforms !== null ? b : null;
}

/** The change in one guard's results. A count the server's report cannot settle is null. */
export function shapeDelta(report: GuardReport, baseline: ValidationBaseline | null): ShapeDelta {
  const before = baseline?.blocking ?? null;
  if (report.shapesError || report.status === 'bypassed')
    return { report, conforms: null, before, after: null, introduced: null, resolved: null };
  // a guard skips a write that no shape reads, so the results stay as they were
  if (report.status === 'skipped')
    return {
      report,
      conforms: before === null ? null : before === 0,
      before,
      after: before,
      introduced: 0,
      resolved: 0,
    };
  const after = report.blocking ?? report.results?.length ?? 0;
  const introduced = report.introduced ?? (before === 0 ? after : after === 0 ? 0 : null);
  const gone = before === null || introduced === null ? null : before + introduced - after;
  // counts that contradict each other settle nothing
  const resolved = gone !== null && gone >= 0 ? gone : null;
  return { report, conforms: after === 0, before, after, introduced, resolved };
}

/** How many results a complete list would hold. ShEx's total counts conforming nodes too. */
const reportable = (r: GuardReport) =>
  (r.language === 'shex' ? r.blocking : (r.total ?? r.blocking)) ?? 0;

const NAMES: Record<string, string> = { shacl: 'SHACL', shex: 'ShEx' };
export const languageName = (r: GuardReport) => NAMES[r.language ?? 'shacl'] ?? 'Validation';

function shapesOf(input: ConsequenceInput, target: TargetFacts): Section<ShapeDelta[]> {
  const missing = unread<ShapeDelta[]>(input.facts);
  if (missing) return missing;
  const { validation, outcome, head } = input.facts.report!;
  if (!validation) {
    if (outcome === 'no-change')
      return none('ready', 'The write changes nothing, so no shape result changes.', []);
    return none(
      'unavailable',
      target.validation === null
        ? 'The target has no write-time validation, so no shapes were checked.'
        : 'The preview has no validation report, so the shapes are unchecked.',
    );
  }
  const deltas = (validation.guards?.length ? validation.guards : [validation]).map((r) =>
    shapeDelta(r, baselineOf(target.validation, r.language ?? 'shacl', head)),
  );
  const notes = deltas.flatMap(({ report: r, introduced, resolved, after }) => {
    const name = languageName(r);
    if (r.shapesError) return [`${name} could not run: ${sentence(r.shapesError)}`];
    if (after === null && r.status === 'bypassed')
      return [`${name} validation was bypassed, so its shapes are unchecked.`];
    if (r.status === 'skipped') return [];
    const listed = r.results?.length ?? 0;
    return [
      (r.truncated || listed < reportable(r)) &&
        `${name} lists ${fmtInt(listed)} of ${fmtInt(reportable(r))} results.`,
      introduced === null
        ? `${name} reports the results after the write without saying which are new.`
        : resolved === null &&
          `The ${name} results before the write are unknown, so resolved results cannot be counted.`,
    ].filter((x): x is string => !!x);
  });
  const checked = deltas.some((d) => d.after !== null || d.introduced !== null);
  return none(
    !checked ? 'unavailable' : notes.length || input.provisional ? 'incomplete' : 'ready',
    join(...notes, input.provisional),
    deltas,
  );
}

const ANSWERS =
  'The server does not report which stored answers a write changes, so changed answers are unknown.';

function impactOf(input: ConsequenceInput, facts: Section<Facts>): Section<Impact> {
  const gate = input.gate ?? null;
  if (!gate && !input.overridden && !facts.data)
    return { state: facts.state, data: null, message: facts.message };
  return none('unsupported', ANSWERS, {
    gate,
    overridden: input.overridden ?? null,
    removed: facts.data?.removed ?? null,
    removalsComplete: facts.data?.removalsComplete ?? false,
  });
}

/** The four parts of a preview, each with its state. */
export function consequencesOf(input: ConsequenceInput, target: TargetFacts = {}): Consequences {
  const report = input.facts.report;
  const moved = target.moved ?? (report?.outcome === 'precondition-failed' ? MOVED : null);
  const facts = factsOf(input);
  // an inference read of another head cannot be shown beside these facts
  const other =
    report && input.inferences.report && input.inferences.report.head !== report.head
      ? MOVED
      : null;
  const impact = impactOf(input, facts);
  return {
    outcome: input.facts.busy ? null : (report?.outcome ?? null),
    head: report?.head ?? null,
    facts: dated(facts, moved),
    inferences: input.inferences.requested
      ? dated(inferencesOf(input), moved ?? other)
      : inferencesOf(input),
    shapes: dated(shapesOf(input, target), moved),
    impact:
      moved && impact.data
        ? { ...impact, state: 'stale', message: join(moved, impact.message) }
        : impact,
  };
}

/** The number a tab may show: none unless the count covers every change. */
export function tabCounts(
  c: Consequences,
): Record<'facts' | 'inferences' | 'shapes', number | null> {
  const settled = (s: Section<unknown>) => s.state === 'ready' || s.state === 'incomplete';
  const shapes = c.shapes.data ?? [];
  const known = shapes.length > 0 && shapes.every((d) => d.introduced !== null);
  return {
    facts: settled(c.facts) ? c.facts.data!.total : null,
    inferences: settled(c.inferences)
      ? c.inferences.data!.added + c.inferences.data!.removed
      : null,
    shapes: settled(c.shapes) && known ? shapes.reduce((n, d) => n + (d.introduced ?? 0), 0) : null,
  };
}

// --- RDF values ------------------------------------------------------------------------

/** A changed quad as the N-Quads statement it adds or removes, with its exact terms. */
export const statementOf = (q: DiffQuad) =>
  `${q.subject} ${q.predicate} ${q.object}${q.graph ? ` ${q.graph}` : ''} .`;

/** A term in N-Triples syntax, or null when this parser cannot keep it exactly. */
export function exactTerm(s: string): Term | null {
  if (s.startsWith('_:')) return { type: 'bnode', value: s.slice(2) };
  if (!/^(<(?!<)|")/.test(s)) return null;
  const t = parseTermText(s, {});
  return 'error' in t ? null : t;
}

function exactTriple(q: DiffQuad): [Term, Term, Term] | null {
  const terms = [q.subject, q.predicate, q.object].map(exactTerm);
  return terms.every((t) => t !== null) ? (terms as [Term, Term, Term]) : null;
}

/** A removed quad as the support fact a removal preview takes. */
export function removedFact(q: DiffQuad): SupportFact | null {
  const triple = exactTriple(q);
  const graph = q.graph ? exactTerm(q.graph) : 'default';
  return triple && graph ? { triple, graph, role: 'assertion' } : null;
}

// --- proofs ----------------------------------------------------------------------------

const keyOf = (t: readonly Term[]) => t.map(termKey).join(' ');

export type CandidateDerivation =
  | {
      ok: true;
      tree: Derivation;
      /** The added quads the derivation uses. */
      uses: DiffQuad[];
    }
  | {
      ok: false;
      /** Whether a derivation from the added facts exists that could not be verified. */
      unverified: boolean;
    };

const RDF = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#';
const OWL_IMPORTS = '<http://www.w3.org/2002/07/owl#imports>';
const LIST_LINKS = [`<${RDF}first>`, `<${RDF}rest>`];
/** A call that reads the absence of facts, or one the server gives no name. */
const ABSENCE = /^(noValue|not|builtin)([\s(]|$)/;
/** A call that walks an RDF list, whose links are no premises of the node. */
const LIST = /^list[A-Z]/;

/** Whether a tree shows every premise down to its asserted facts. */
function complete(nodes: Derivation[]): boolean {
  const explained = new Set(nodes.filter((n) => !n.shared).map((n) => n.id));
  return nodes.every((n) => {
    if (n.kind === 'ref' || n.kind === 'unexplained') return false;
    if (n.shared) return explained.has(n.id);
    return n.kind !== 'derived' || !!n.premises?.length;
  });
}

/**
 * The derivation of a gained triple from the state before the write and facts it adds. A
 * why-not hypothesis is a verified tree over that state plus its missing facts, so it
 * holds after the write when the write adds each missing fact to an input graph and leaves
 * every other premise in place. A tree whose premises are not all shown, or whose inputs
 * the write can change, proves nothing. `inputs` are the ones both routes read.
 */
export function candidateDerivation(
  result: WhyNotExplanation,
  facts: Facts,
  inputs: ReasonInputs,
): CandidateDerivation {
  const graphs = namedGraphs(inputs);
  const graphOf = (q: DiffQuad) => {
    if (!q.graph) return 'default';
    const g = exactTerm(q.graph);
    return g?.type === 'uri' ? g.value : null;
  };
  const isInput = (q: DiffQuad) => {
    const g = graphOf(q);
    return g !== null && graphs.has(g);
  };
  const changes = [...facts.added, ...facts.removed];
  const allListed = facts.removalsComplete && changes.length === facts.total;
  // an import, or a graph that appears or goes, can change which graphs are imported
  const importsKept = allListed && changes.every((q) => isInput(q) && q.predicate !== OWL_IMPORTS);
  const listsKept = allListed && !changes.some((q) => LIST_LINKS.includes(q.predicate));

  const added = new Map<string, DiffQuad>();
  for (const q of facts.added) {
    const t = exactTriple(q);
    if (t && (isInput(q) || !added.has(keyOf(t)))) added.set(keyOf(t), q);
  }
  const removed = new Set<string>();
  let removalsKnown = facts.removalsComplete;
  for (const q of facts.removed) {
    const t = exactTriple(q);
    // a removal that this parser cannot read could be a premise
    if (t) removed.add(keyOf(t));
    else removalsKnown = false;
  }
  const key = (t: WhyTriple) => keyOf([t.s, t.p, t.o]);

  let unverified = false;
  for (const h of result.hypotheses ?? []) {
    if (h.placeholders.length || !h.missing.length) continue;
    const uses = h.missing.map((t) => added.get(key(t)));
    if (!uses.every((q) => q !== undefined)) continue;
    const missing = new Set(h.missing.map(key));
    const nodes = walk(h.tree);
    const holds =
      removalsKnown &&
      uses.every(isInput) &&
      complete(nodes) &&
      nodes.every((n) => {
        if (n.builtins?.some((b) => ABSENCE.test(b.call) || (LIST.test(b.call) && !listsKept)))
          return false;
        // it rests on the feature having no second geometry
        if (n.rule?.name === 'geo-default-geometry') return false;
        if (n.kind !== 'asserted') return true;
        if (n.missing) return missing.has(key(n.triple));
        return (
          !removed.has(key(n.triple)) &&
          n.graph !== undefined &&
          (graphs.has(n.graph) || importsKept)
        );
      });
    if (holds) return { ok: true, tree: h.tree, uses };
    unverified = true;
  }
  return { ok: false, unverified };
}

/**
 * A commit to read supports from for what only the candidate holds. It is `exact` when it
 * has the candidate's facts and is read under the program of the comparison. Otherwise its
 * supports are an inspection and no proof, and `limit` says why.
 */
export type SupportState = {
  ds: string;
  commit: number;
  notice: string;
  exact: boolean;
  limit?: string;
};

export type InferenceProof =
  | { kind: 'before'; triple: WhyTriple }
  | { kind: 'candidate'; triple: WhyTriple }
  | { kind: 'class'; classIri: string; state: SupportState | null };

/**
 * How to prove a row. A lost inference holds before the write, so it is explained there. A
 * gained one is derived from that state and the added facts. An unsatisfiable class has
 * minimal supports, which need a commit that entails it.
 */
export function proofOf(
  [s, p, o]: [Term, Term, Term],
  change: 'gained' | 'lost',
  candidate: SupportState | null,
): InferenceProof {
  const triple = { s, p, o };
  const unsatisfiable =
    s.type === 'uri' && p.value === RDFS_SUBCLASS_OF && o.type === 'uri' && o.value === OWL_NOTHING;
  if (unsatisfiable && (change === 'lost' || candidate))
    return { kind: 'class', classIri: s.value, state: change === 'gained' ? candidate : null };
  return { kind: change === 'lost' ? 'before' : 'candidate', triple };
}
