// What a move of the time slider changed in the meaning of the data: the class hierarchy,
// the entailments and the shape violations of two commits. The reads and the shape of each
// answer live here, and lib/time-scrub.svelte.ts keeps them in step with the slider.
import * as api from './api';
import type { EntailmentDiff, ShaclReport, ShaclResult } from './api';
import { fmtInt } from './format';
import { ontologyDiff, type AxiomItem, type OntologyDiff } from './ontology';
import { timeFailure, type Range } from './timeline';

/** Whose rules and shapes a commit is read under. */
export type Meaning = 'current' | 'recorded';

export type SurfaceName = 'hierarchy' | 'entailments' | 'shapes';

/** One of the three deltas on screen. A failed read is never a delta without changes. */
export type Surface<T> =
  | { status: 'loading' }
  | { status: 'ready'; value: T; range: Range }
  /** The delta of `range`, shown while the slider is elsewhere and its delta loads. */
  | { status: 'stale'; value: T; range: Range }
  /** The read failed. `retry` is false when reading again cannot help. */
  | { status: 'unavailable'; message: string; detail?: string; retry: boolean }
  /** This server or dataset does not answer the question at all. */
  | { status: 'unsupported'; message: string };

export type Failure = Extract<Surface<never>, { status: 'unavailable' | 'unsupported' }>;

export type HierarchyDelta = {
  classesAdded: string[];
  classesRemoved: string[];
  /** Subclass, equivalence and disjoint-union axioms. */
  linksAdded: AxiomItem[];
  linksRemoved: AxiomItem[];
  /** The other terminology axioms, such as domains and property axioms. */
  otherAdded: number;
  otherRemoved: number;
  /** The server listed only part of the axioms, so every count is a lower bound. */
  truncated: boolean;
};

export type Severities = { violation: number; warning: number; info: number };
export type ShapesDelta = {
  before: Severities;
  after: Severities;
  introduced: ShaclResult[];
  resolved: ShaclResult[];
};

type Read<T> = (range: Range, signal?: AbortSignal) => Promise<T>;

export type ScrubReads = {
  commit: (ref: string, signal?: AbortSignal) => Promise<Pick<api.Commit, 'seq' | 'parent'>>;
  hierarchy: Read<HierarchyDelta>;
  entailments: Read<EntailmentDiff>;
  shapes: Read<ShapesDelta>;
  /**
   * The same deltas with each commit read under the rules and shapes in force at it. No
   * server route reports those today, so `scrubReads` leaves this out and the recorded
   * meaning is unsupported.
   */
  recorded?: { entailments: Read<EntailmentDiff>; shapes: Read<ShapesDelta> };
};

export const RECORDED_UNSUPPORTED: Failure = {
  status: 'unsupported',
  message:
    'This server does not report which rules and shapes were in force at a commit. Current meaning reads both commits under the rules and shapes of today.',
};

const LINKS = new Set(['SubClassOf', 'EquivalentClasses', 'DisjointUnion']);

export function hierarchyDelta(d: OntologyDiff): HierarchyDelta {
  const split = (items: AxiomItem[]) => {
    const classes: string[] = [];
    const links: AxiomItem[] = [];
    let other = 0;
    for (const x of items) {
      if (x.type === 'Declaration' && x.axiom.kind === 'Class' && typeof x.axiom.iri === 'string')
        classes.push(x.axiom.iri);
      else if (LINKS.has(x.type)) links.push(x);
      else other++;
    }
    return { classes, links, other };
  };
  const added = split(d.added);
  const removed = split(d.removed);
  return {
    classesAdded: added.classes,
    classesRemoved: removed.classes,
    linksAdded: added.links,
    linksRemoved: removed.links,
    otherAdded: added.other,
    otherRemoved: removed.other,
    truncated: d.truncated,
  };
}

function severities(results: readonly ShaclResult[]): Severities {
  const out = { violation: 0, warning: 0, info: 0 };
  for (const r of results) {
    const severity = String(r.severity.value);
    if (severity.endsWith('#Violation')) out.violation++;
    else if (severity.endsWith('#Warning')) out.warning++;
    else out.info++;
  }
  return out;
}

/** The results only one of two reports has. Equal results are counted, not collapsed. */
export function shapesDelta(before: ShaclReport, after: ShaclReport): ShapesDelta {
  const key = (r: ShaclResult) =>
    JSON.stringify([
      r.focusNode,
      r.resultPath,
      r.value,
      r.sourceShape,
      r.sourceConstraintComponent,
      // tells the SPARQL constraints of one shape apart
      r.sourceConstraint ?? null,
      r.severity,
    ]);
  const only = (these: readonly ShaclResult[], those: readonly ShaclResult[]) => {
    const left = new Map<string, number>();
    for (const r of those) left.set(key(r), (left.get(key(r)) ?? 0) + 1);
    return these.filter((r) => {
      const n = left.get(key(r)) ?? 0;
      if (n) left.set(key(r), n - 1);
      return !n;
    });
  };
  return {
    before: severities(before.results),
    after: severities(after.results),
    introduced: only(after.results, before.results),
    resolved: only(before.results, after.results),
  };
}

/** An answer about other commits than the ones asked for is a failure, not a delta. */
function confirm(range: Range, from: unknown, to: unknown) {
  if (from !== range.from || to !== range.to)
    throw new Error(
      `The server did not confirm that it compared commit ${range.from} with commit ${range.to}.`,
    );
}

/** The reads of a dataset or branch. */
export function scrubReads(target: string): ScrubReads {
  return {
    commit: (ref, signal) => api.commit(target, ref, signal),
    async hierarchy(range, signal) {
      const d = await ontologyDiff(
        target,
        { graph: null, imports: true },
        range.from,
        range.to,
        signal,
      );
      confirm(range, d.from, d.to);
      return hierarchyDelta(d);
    },
    async entailments(range, signal) {
      // The program is the one recorded on the branch the request is bound to, whatever
      // branch a selector names, so the branch goes with the dataset.
      const d = await api.entailmentDiff(target, String(range.from), String(range.to), {
        signal,
      });
      confirm(range, d.from?.commit, d.to?.commit);
      return d;
    },
    async shapes(range, signal) {
      const [before, after] = await Promise.all([
        api.guardReportAt(target, range.from, signal),
        api.guardReportAt(target, range.to, signal),
      ]);
      return shapesDelta(before, after);
    },
  };
}

/** What a refused read means for a surface. */
export function scrubFailure(surface: SurfaceName | 'commit', e: unknown): Failure {
  const gone = timeFailure(e);
  if (gone)
    return { status: 'unavailable', message: `${gone.title}.`, detail: gone.detail, retry: false };
  const message = api.errorMessage(e);
  if (e instanceof api.ApiError) {
    if (e.status === 501 || e.status === 405 || e.code === 'history-unsupported')
      return { status: 'unsupported', message };
    // A server without a `/$/…` route takes `$` for the dataset.
    if (e.status === 404 && /^no such dataset: \/?\$/i.test(e.message))
      return { status: 'unsupported', message: 'This server does not offer this comparison.' };
    if (surface === 'entailments' && e.status === 400 && /recorded materialization/.test(e.message))
      return {
        status: 'unsupported',
        message: 'This dataset has no reasoning program. Materialize inferences to record one.',
      };
    if (surface === 'shapes' && e.status === 404 && /no write-time validation/.test(e.message))
      return {
        status: 'unsupported',
        message: 'This dataset has no write-time validation, so there are no shapes to check.',
      };
    if (surface === 'shapes' && e.status === 400 && /validates ShEx/.test(e.message))
      return {
        status: 'unsupported',
        message: 'Write-time validation uses ShEx here. Violations are compared for SHACL only.',
      };
  }
  return { status: 'unavailable', message, retry: true };
}

const change = (added: number, removed: number) =>
  added || removed ? `+${fmtInt(added)} −${fmtInt(removed)}` : 'no change';

/**
 * "classes +1 −0, links +2 −0", for a heading and for the live region. In a truncated diff a
 * count is a lower bound, and a zero says only that the listed part held none.
 */
export function hierarchyText(d: HierarchyDelta): string {
  const part = (added: number, removed: number) => {
    if (!d.truncated) return change(added, removed);
    return added || removed ? `at least ${change(added, removed)}` : 'unknown';
  };
  const classes = part(d.classesAdded.length, d.classesRemoved.length);
  const links = part(d.linksAdded.length, d.linksRemoved.length);
  return `classes ${classes}, links ${links}${d.truncated ? ' (incomplete)' : ''}`;
}

export const entailmentsText = (d: Pick<EntailmentDiff, 'added' | 'removed'>) =>
  change(d.added, d.removed);

const total = (s: Severities) => s.violation + s.warning + s.info;

/** "3 → 1 results". */
export function shapesText(d: ShapesDelta): string {
  return `${fmtInt(total(d.before))} → ${fmtInt(total(d.after))} results`;
}
