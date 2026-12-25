// Which commits changed what the data means (its ontology, its rules or its shapes) and
// which changed data only. The commit catalog does not say, so the marks come from the
// change log: `GET /{ds}/history` lists the changes whose predicate or type belongs to a
// vocabulary. A commit is called a data commit only when the log covers it and names no
// such change. Anything the log could not answer for stays unknown.
import * as api from './api';
import type { HistoryChanges, HistoryOptions } from './api';
import { fmtInt } from './format';
import type { Range } from './timeline';

export type Aspect = 'ontology' | 'rules' | 'shapes';
export const ASPECTS: readonly Aspect[] = ['ontology', 'rules', 'shapes'];

export type MeaningMarks = {
  /** The first commit the marks cover. The log starts at commit 1, so commit 0 is unknown. */
  from: number;
  /** The last commit the marks cover. Later commits are unknown. */
  to: number;
  /** What each marked commit changed. */
  changed: ReadonlyMap<number, ReadonlySet<Aspect>>;
  /** Commits whose changes could not be classified, both ends included. */
  unknown: readonly Range[];
};

/** What the marks say about a run of commits. */
export type Mark = {
  aspects: Aspect[];
  /** Some commit of the run could not be classified. */
  unknown: boolean;
};

const RDF = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#';
const RDFS = 'http://www.w3.org/2000/01/rdf-schema#';
const OWL = 'http://www.w3.org/2002/07/owl#';
const SH = 'http://www.w3.org/ns/shacl#';
const SHNEX = 'http://www.w3.org/ns/shacl-node-expr#';
const SWRL = 'http://www.w3.org/2003/11/swrl#';
/** Materialized inferences follow from the meaning. They do not change it. */
const INFERRED = '<urn:x-sparkles:inferred>';

const words = (ns: string, names: string) =>
  names
    .trim()
    .split(/\s+/)
    .map((n) => ns + n);

const PREDICATES: Record<Aspect, string[]> = {
  ontology: [
    ...words(RDFS, 'subClassOf subPropertyOf domain range'),
    ...words(
      OWL,
      `equivalentClass equivalentProperty disjointWith disjointUnionOf propertyDisjointWith
       inverseOf propertyChainAxiom hasKey imports unionOf intersectionOf complementOf oneOf
       onProperty onProperties onClass onDataRange onDatatype withRestrictions someValuesFrom
       allValuesFrom hasValue hasSelf cardinality minCardinality maxCardinality
       qualifiedCardinality minQualifiedCardinality maxQualifiedCardinality
       datatypeComplementOf members`,
    ),
  ],
  rules: [
    ...words(SH, 'rule construct subject predicate object condition entailment'),
    ...words(SWRL, 'body head'),
  ],
  shapes: [
    ...words(
      SH,
      `targetClass targetNode targetSubjectsOf targetObjectsOf target targetWhere property path
     node class datatype nodeKind minCount maxCount minInclusive maxInclusive minExclusive
     maxExclusive minLength maxLength pattern flags languageIn uniqueLang equals disjoint
     lessThan lessThanOrEquals not and or xone qualifiedValueShape qualifiedMinCount
     qualifiedMaxCount qualifiedValueShapesDisjoint closed ignoredProperties hasValue in
     severity deactivated sparql select ask inversePath alternativePath zeroOrMorePath
     oneOrMorePath zeroOrOnePath shapesGraph memberShape minListLength maxListLength
     uniqueMembers expression nodeByExpression values defaultValue nodes filterShape
     intersection union sparqlExpr bodyExpression keyParameter parameter optional validator
     nodeValidator propertyValidator prefixes declare prefix namespace message name
     description order group`,
    ),
    // node expressions, in targets, values, defaults, `sh:deactivated` and `sh:expression`
    ...words(
      SHNEX,
      `var pathValues exists if then else distinct intersection concat remove nodes
       filterShape limit offset orderBy desc flatMap findFirst matchAll count min max sum
       instancesOf nodesMatching conformsToShape arg`,
    ),
  ],
};

const TYPES: Record<Aspect, string[]> = {
  ontology: [
    ...words(RDFS, 'Class Datatype'),
    ...words(RDF, 'Property'),
    ...words(
      OWL,
      `Ontology Class Restriction ObjectProperty DatatypeProperty AnnotationProperty
       FunctionalProperty InverseFunctionalProperty TransitiveProperty SymmetricProperty
       AsymmetricProperty ReflexiveProperty IrreflexiveProperty AllDisjointClasses
       AllDisjointProperties`,
    ),
  ],
  rules: [...words(SH, 'TripleRule SPARQLRule'), ...words(SWRL, 'Imp')],
  shapes: words(
    SH,
    `NodeShape PropertyShape Shape PropertyGroup ConstraintComponent Parameter
     SPARQLAskValidator SPARQLSelectValidator SPARQLFunction NamedParameterExpressionFunction
     ListParameterExpressionFunction`,
  ),
};

/** Cells of RDF lists: a member of `sh:in` or `owl:unionOf` can change with no other change. */
const LIST = words(RDF, 'first rest');

/** Pages read for each question. The commits past the last page stay unknown. */
const MAX_PAGES = 5;

/** Terms in one request, which keeps its URL within the 8 KiB that proxies accept. */
const MAX_TERMS = 60;

function chunks(terms: readonly string[]): string[][] {
  const out: string[][] = [];
  for (let i = 0; i < terms.length; i += MAX_TERMS) out.push(terms.slice(i, i + MAX_TERMS));
  return out;
}

type Found = { from: number; to: number; commits: Set<number>; unknown: Range[] };

/**
 * The commits with a change that matches `match`, newest first. A page is cut in the middle
 * of a commit, and one match is all a commit needs, so the next page starts before it.
 */
async function matching(
  read: (opts: HistoryOptions) => Promise<HistoryChanges>,
  match: Pick<HistoryOptions, 'predicate' | 'object'>,
): Promise<Found> {
  const commits = new Set<number>();
  const unknown: Range[] = [];
  let from = 0;
  let to: number | undefined;
  let before: number | undefined;
  for (let page = 0; ; page++) {
    const h = await read({
      ...match,
      order: 'desc',
      ...(before === undefined ? {} : { to: `commit:${before}` }),
    });
    if (to === undefined) {
      from = h.from;
      to = h.to;
      unknown.push(...h.unrecorded.map(({ from, to }) => ({ from, to })));
    }
    for (const c of h.changes) if (c.graph !== INFERRED) commits.add(c.commit);
    const last = h.changes.at(-1)?.commit;
    if (!h.truncated || last === undefined) break;
    // the page held inferences of this commit only, and the rest of it was not listed
    if (!commits.has(last)) unknown.push({ from: last, to: last });
    before = last - 1;
    if (before < h.from) break;
    if (page + 1 >= MAX_PAGES) {
      unknown.push({ from: h.from, to: before });
      break;
    }
  }
  return { from, to: to ?? 0, commits, unknown };
}

/** Read the marks of every commit of a branch from its change log. */
export async function readMeaningMarks(
  target: string,
  signal?: AbortSignal,
  history: typeof api.historyChanges = api.historyChanges,
): Promise<MeaningMarks> {
  const read = (opts: HistoryOptions) => history(target, { ...opts, signal });
  const [list, ...found] = await Promise.all([
    matching(read, { predicate: LIST }),
    ...ASPECTS.flatMap((aspect) => [
      ...chunks(PREDICATES[aspect]).map((predicate) =>
        matching(read, { predicate }).then((f) => ({ aspect, ...f })),
      ),
      matching(read, { predicate: `${RDF}type`, object: TYPES[aspect] }).then((f) => ({
        aspect,
        ...f,
      })),
    ]),
  ]);
  const changed = new Map<number, Set<Aspect>>();
  for (const f of found)
    for (const seq of f.commits) {
      const at = changed.get(seq) ?? new Set<Aspect>();
      changed.set(seq, at.add(f.aspect));
    }
  const unknown = [...list.unknown, ...found.flatMap((f) => f.unknown)];
  // a list on its own may belong to an axiom, a shape or the data
  for (const seq of list.commits) if (!changed.has(seq)) unknown.push({ from: seq, to: seq });
  return {
    from: Math.max(list.from, ...found.map((f) => f.from)),
    to: Math.min(list.to, ...found.map((f) => f.to)),
    changed,
    unknown: mergeRanges(unknown),
  };
}

function mergeRanges(ranges: Range[]): Range[] {
  const out: Range[] = [];
  for (const r of [...ranges].sort((a, b) => a.from - b.from)) {
    const last = out.at(-1);
    if (last && r.from <= last.to + 1) last.to = Math.max(last.to, r.to);
    else out.push({ ...r });
  }
  return out;
}

/** What the marks say about the commits `first` to `last`. */
export function markOf(marks: MeaningMarks, first: number, last = first): Mark {
  const seen = new Set<Aspect>();
  for (const [seq, aspects] of marks.changed)
    if (seq >= first && seq <= last) for (const a of aspects) seen.add(a);
  return {
    aspects: ASPECTS.filter((a) => seen.has(a)),
    unknown:
      first < marks.from ||
      last > marks.to ||
      marks.unknown.some((r) => r.from <= last && r.to >= first),
  };
}

/**
 * "Changed ontology and shapes", "Data only" or "Not classified". Without the kind of a
 * single commit, as for a run of commits, it says "No change of meaning".
 */
export function markText(mark: Mark, kind?: string): string {
  const n = mark.aspects.length;
  if (n) {
    const names =
      n === 1
        ? mark.aspects[0]
        : `${mark.aspects.slice(0, -1).join(', ')} and ${mark.aspects[n - 1]}`;
    return `Changed ${names}`;
  }
  if (mark.unknown) return 'Not classified';
  if (kind === 'reason' || kind === 'reason-clear') return 'Inferences only';
  return kind ? 'Data only' : 'No change of meaning';
}

/** Whether the marks classify every commit from the first one to the last they were read at. */
export const marksComplete = (marks: MeaningMarks): boolean =>
  marks.from <= 0 && !marks.unknown.length;

/** "3 commits changed meaning" for the legend. It never vouches for unclassified commits. */
export function marksSummary(marks: MeaningMarks): string {
  const n = marks.changed.size;
  const partial = !marksComplete(marks);
  if (n === 0)
    return partial ? 'No classified commit changed meaning' : 'No listed commit changed meaning';
  const text = `${fmtInt(n)} ${n === 1 ? 'commit' : 'commits'} changed meaning`;
  return partial ? `${text}, some not classified` : text;
}
