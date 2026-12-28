// The validation overlay of the Workbench's schema diagram (docs/specs/
// U07-data-quality-and-schema-diagram.md §2.2, ROADMAP item 120). It has two sources that
// stay apart. The declared constraints of the write-time shapes are compared with the
// values that a class profile observed, and a validation report is counted per class of its
// focus nodes. Both cover SHACL shapes, and the constraints also cover a ShEx guard.

import { json, type ClassProfile, type ConstraintsLayer, type PropertyConstraint } from './api';
import { constraintSummary, enforcementText } from './explore';
import { fmtInt } from './format';
import { multiplicity } from './shape-diagram';
import { badges, type Badge, type VResult } from './validation-overlay';

/** How the observed values of a class stand against one declared constraint. */
export type Check = {
  path: string;
  inverse: boolean;
  /** `max 1 · datatype xsd:string`, as the schema browser writes it. */
  declared: string;
  /** `0..3`: the least and the most values one instance has, or null when not observed. */
  observed: string | null;
  /** `differs`: an instance is outside a bound. `unknown`: the profile cannot tell. */
  state: 'agrees' | 'differs' | 'unknown';
  /** What differs, such as `max 1 declared, 3 observed`. */
  reasons: string[];
  /** `enforced on write`, in words. */
  enforcement: string;
  constraint: PropertyConstraint;
};

/** `GET /$/schema/{ds}/constraints`: the shapes of the write-time validation, or none. */
export async function guardConstraints(
  ds: string,
  opts: { at?: string; signal?: AbortSignal } = {},
): Promise<ConstraintsLayer> {
  const q = new URLSearchParams(opts.at ? { at: opts.at } : {});
  const r = await json<{ constraints?: ConstraintsLayer }>(
    `/api/v1/datasets/${encodeURIComponent(ds)}/schema/constraints${q.size ? `?${q}` : ''}`,
    { signal: opts.signal, cache: 'no-store' },
  );
  return r?.constraints ?? { sources: [] };
}

const plural = (n: number, w: string) => `${fmtInt(n)} ${w}${n === 1 ? '' : 's'}`;

/** One declared constraint against the profile of its class. */
function check(
  c: PropertyConstraint,
  profile: ClassProfile | undefined,
  short: (iri: string) => string,
): Check {
  const out: Check = {
    path: c.path,
    inverse: !!c.inverse,
    declared: constraintSummary(c, short),
    observed: null,
    state: 'unknown',
    reasons: [],
    enforcement: enforcementText(c.enforcement).text,
    constraint: c,
  };
  // a profile counts the values of an instance and not the subjects that point at it
  if (!profile || c.inverse || !profile.instances) return out;
  const p = profile.properties.find((x) => x.predicate === c.path);
  const without = profile.instances - (p?.instances ?? 0);
  // `minPerInstance` leaves out the instances without a value
  const min = without > 0 ? 0 : (p?.minPerInstance ?? 0);
  const max = p?.maxPerInstance ?? 0;
  out.observed = multiplicity(min, max);
  if (c.minCount != null && min < c.minCount)
    out.reasons.push(`min ${c.minCount} declared, ${min} observed`);
  if (c.maxCount != null && max > c.maxCount)
    out.reasons.push(`max ${c.maxCount} declared, ${max} observed`);
  if (c.datatype && p) {
    const o = p.objects;
    const others =
      (o.iri ?? 0) +
      (o.blank ?? 0) +
      (o.tripleTerm ?? 0) +
      (o.literals ?? [])
        .filter((l) => l.datatype !== c.datatype)
        .reduce((n, l) => n + l.triples, 0);
    if (others) out.reasons.push(`${plural(others, 'value')} not of ${short(c.datatype)}`);
  }
  // the checks above cover the counts and the datatype, and nothing else
  const covered = !c.class?.length && !c.nodeKind && !c.values?.length && !c.other?.length;
  out.state = out.reasons.length ? 'differs' : covered ? 'agrees' : 'unknown';
  return out;
}

/** The checks of every constrained class, by class. */
export function classChecks(
  layer: ConstraintsLayer,
  profiles: ReadonlyMap<string, ClassProfile>,
  short: (iri: string) => string,
): Map<string, Check[]> {
  const out = new Map<string, Check[]>();
  for (const s of layer.sources)
    for (const c of s.classes)
      out.set(c.class, [
        ...(out.get(c.class) ?? []),
        ...c.properties.map((p) => check(p, profiles.get(c.class), short)),
      ]);
  return out;
}

/** A badge per class: a warning with the constraints that differ, or the number declared. */
export function checkBadges(checks: ReadonlyMap<string, Check[]>): Map<string, Badge> {
  const out = new Map<string, Badge>();
  for (const [cls, list] of checks) {
    if (!list.length) continue;
    const differ = list.filter((c) => c.state === 'differs').length;
    out.set(
      cls,
      differ
        ? {
            count: differ,
            worst: 'warning',
            text: `⚠${differ}`,
            words: `${fmtInt(differ)} of ${plural(list.length, 'declared constraint')} ${differ === 1 ? 'differs' : 'differ'} from the data`,
          }
        : {
            count: list.length,
            worst: 'info',
            text: `ⓘ${list.length}`,
            words: plural(list.length, 'declared constraint'),
          },
    );
  }
  return out;
}

/** What an edge of the diagram adds for its property: `declared 0..1 ⚠`. */
export function edgeNote(checks: readonly Check[] | undefined, property: string | undefined) {
  const c = checks?.find(
    (x) =>
      x.path === property &&
      !x.inverse &&
      (x.constraint.minCount != null || x.constraint.maxCount != null),
  );
  if (!c) return '';
  const mark = c.state === 'differs' ? ' ⚠' : c.state === 'agrees' ? ' ✓' : '';
  return `declared ${multiplicity(c.constraint.minCount, c.constraint.maxCount)}${mark}`;
}

// --- a validation report by class ---------------------------------------------------

/** The most results whose focus nodes are looked up. */
export const MAX_RESULTS = 2000;
const TYPE_BATCH = 200;

type Row = Record<string, { type: string; value: unknown } | undefined>;

/** The query for the classes of some focus nodes, in every graph the caller reads. */
export function focusTypesQuery(iris: readonly string[]): string {
  const values = iris.map((i) => `<${i}>`).join(' ');
  return `SELECT DISTINCT ?n ?c WHERE { VALUES ?n { ${values} } { ?n a ?c } UNION { GRAPH ?g { ?n a ?c } } }`;
}

/** Results by the class of their focus node, with the ones no class can be found for. */
export type ClassResults = {
  byClass: Map<string, VResult[]>;
  total: number;
  /** Results on blank nodes and on nodes without a class. */
  unplaced: number;
  /** Results beyond `MAX_RESULTS`, which were not looked up. */
  skipped: number;
};

export async function resultsByClass(
  results: readonly VResult[],
  select: (query: string) => Promise<Row[]>,
): Promise<ClassResults> {
  const taken = results.slice(0, MAX_RESULTS);
  const iris = [
    ...new Set(
      taken
        .filter((r) => r.focus.type === 'uri')
        .map((r) => String(r.focus.value))
        // an IRI from a report goes into a query text
        .filter((i) => !/[\s<>"{}|\\^`]/.test(i)),
    ),
  ];
  const types = new Map<string, string[]>();
  for (let i = 0; i < iris.length; i += TYPE_BATCH)
    for (const row of await select(focusTypesQuery(iris.slice(i, i + TYPE_BATCH)))) {
      if (row.n?.type !== 'uri' || row.c?.type !== 'uri') continue;
      const n = String(row.n.value);
      const c = String(row.c.value);
      const l = types.get(n) ?? [];
      if (!l.includes(c)) types.set(n, [...l, c]);
    }
  const byClass = new Map<string, VResult[]>();
  let unplaced = 0;
  for (const r of taken) {
    const classes = r.focus.type === 'uri' ? types.get(String(r.focus.value)) : undefined;
    if (!classes) {
      unplaced++;
      continue;
    }
    for (const c of classes) {
      const l = byClass.get(c);
      if (l) l.push(r);
      else byClass.set(c, [r]);
    }
  }
  return { byClass, total: results.length, unplaced, skipped: results.length - taken.length };
}

/** A badge per class with its results, worst severity first. */
export const resultBadges = (r: ClassResults) => badges(r.byClass);
