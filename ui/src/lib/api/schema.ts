import { ApiError, enc, json, workspaceRead } from './client';

/** A plain or language-tagged literal (labels, comments). */
export type Lit = { value: string; lang?: string };
export type KindCount = { triples: number; distinct: number };

export type SchemaClass = {
  iri: string;
  /** rdf:, rdfs:, owl:, xsd: or sh: namespace */
  builtin: boolean;
  /** Distinct subjects typed with the class in the selected graphs. */
  observed: { instances: number };
  declared: {
    types: string[];
    superClasses: string[];
    equivalentClasses: string[];
    disjointWith: string[];
    /** Anonymous superclasses in the OWL 2 Manchester Syntax, IRIs in angle brackets. */
    superClassExpressions?: string[];
    /** Anonymous equivalent classes, rendered the same way. */
    equivalentClassExpressions?: string[];
    labels: Lit[];
    comments: Lit[];
  };
};

export type LiteralGroup = {
  datatype: string;
  triples: number;
  distinct: number;
  languages?: { lang: string; direction?: 'ltr' | 'rtl'; triples: number }[];
};

export type SchemaPredicate = {
  iri: string;
  builtin: boolean;
  /** Exact counts at the report's snapshot: measurements, not constraints. */
  observed: {
    triples: number;
    distinctSubjects: number;
    distinctObjects: number;
    maxPerSubject: number;
    subjectsWithMultiple: number;
    objects: {
      iri?: KindCount;
      blank?: KindCount;
      tripleTerm?: KindCount;
      literals: LiteralGroup[];
    };
    /** With `detail: ['subjectClasses']`: the classes of the subjects, by class IRI. */
    subjectClasses?: { class: string; triples: number; subjects: number }[];
    /** With `detail: ['subjectClasses']`: subjects without an IRI class. */
    untypedSubjects?: { triples: number; subjects: number };
  };
  declared: {
    types: string[];
    domains: string[];
    ranges: string[];
    superProperties: string[];
    inverseOf: string[];
    /** Anonymous domains and ranges in the OWL 2 Manchester Syntax. */
    domainExpressions?: string[];
    rangeExpressions?: string[];
    labels: Lit[];
    comments: Lit[];
  };
};

export type Page<T> = { items: T[]; total: number; next: string | null };

/**
 * What checks a SHACL constraint: write-time validation that refuses a write breaking
 * it, write-time validation that commits the write and reports it, or nothing until
 * the data is validated on request.
 */
export type Enforcement = 'reject-on-write' | 'warn-on-write' | 'validated-on-request';

/** One property shape with a predicate path. */
export type PropertyConstraint = {
  path: string;
  /** The constraint is on the subjects that point at the instance over `path` (ShEx `^p`). */
  inverse?: boolean;
  shape?: string;
  severity: string;
  enforcement: Enforcement;
  minCount?: number;
  maxCount?: number;
  datatype?: string;
  class?: string[];
  nodeKind?: string;
  /** The value set of a ShEx node constraint, as N-Triples terms. */
  values?: string[];
  /** Constraint components of the shape's other constraints. */
  other?: string[];
};

export type ClassConstraints = {
  class: string;
  shapes: string[];
  closed: boolean;
  properties: PropertyConstraint[];
  /** Property shapes whose path is not a single predicate (not listed). */
  otherPaths: number;
};

export type ConstraintSource = {
  /** `guard`: the write-time validation's shapes; `graphs`: shapes graphs named by the request. */
  kind: 'guard' | 'graphs';
  graphs: string[];
  file?: boolean;
  mode?: string;
  threshold?: string;
  shapes: number;
  otherTargets: number;
  classes: ClassConstraints[];
};

/** The SHACL constraints layer of the schema report: declared, never observed. */
export type ConstraintsLayer = { sources: ConstraintSource[] };

/** The state a schema report was computed at. */
export type SchemaSnapshot = {
  version: number;
  /** The commit (reports since per-commit maintenance). */
  commit?: number;
  generation: string;
  computedAt: string;
};

export type SchemaSummary = {
  schemaFormat: 1;
  dataset: string;
  snapshot: SchemaSnapshot;
  selection: {
    graph: string;
    declaredGraph: string;
    reasoning: boolean;
    declared: 'asserted' | 'all';
  };
  totals: {
    triples: number;
    classes: number;
    predicates: number;
    anonymousTypeTargets: number;
    anonymousClassExpressions: number;
  };
  ontology: {
    iri: string;
    labels: Lit[];
    versionInfo: Lit[];
    comments: Lit[];
  }[];
  hierarchy: { roots: string[]; cycles: string[][] };
  classes: Page<SchemaClass>;
  predicates: Page<SchemaPredicate>;
  /** The write-time validation's SHACL shapes by default, or the sources of `shapes`. */
  constraints?: ConstraintsLayer;
};

export type SchemaOptions = {
  /** `default`, `union` or a graph IRI. */
  graph?: string;
  /** Graph read for declarations (server default: the same as `graph`). */
  declaredGraph?: string;
  /** Count materialized inferences (server default: yes, when present). */
  reasoning?: boolean;
  declared?: 'asserted' | 'all';
  /** Shapes of the constraints layer: `guard`, `default`, `none` or graph IRIs. */
  shapes?: string[];
  /** Extra per-predicate details, at extra cost. */
  detail?: 'subjectClasses'[];
  /** Page size (1–10000). */
  limit?: number;
  timeout?: number;
  /** Read the state at a commit, time or snapshot (`42`, `commit:42`, `snapshot:NAME`). */
  at?: string;
  signal?: AbortSignal;
};

function schemaParams(opts: SchemaOptions, cursor?: string): string {
  const p = new URLSearchParams();
  if (opts.at) p.set('at', opts.at);
  if (opts.graph) p.set('graph', opts.graph);
  if (opts.declaredGraph) p.set('declaredGraph', opts.declaredGraph);
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  if (opts.declared) p.set('declared', opts.declared);
  for (const s of opts.shapes ?? []) p.append('shapes', s);
  if (opts.detail?.length) p.set('detail', opts.detail.join(','));
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.timeout != null) p.set('timeout', String(opts.timeout));
  if (cursor) p.set('cursor', cursor);
  const s = p.toString();
  return s ? `?${s}` : '';
}

/** `GET /api/v1/datasets/{ds}/schema`: the report with the first page of classes and predicates. */
export const schemaSummary = (ds: string, opts: SchemaOptions = {}) =>
  json<SchemaSummary>(
    `/api/v1/datasets/${enc(ds)}/schema${schemaParams(opts)}`,
    workspaceRead(opts.signal),
  );

/** One page of `GET /api/v1/datasets/{ds}/schema/classes|predicates` after `cursor`. */
export function schemaPage<K extends 'classes' | 'predicates'>(
  ds: string,
  list: K,
  cursor: string,
  opts: SchemaOptions = {},
): Promise<Page<K extends 'classes' ? SchemaClass : SchemaPredicate>> {
  return json(
    `/api/v1/datasets/${enc(ds)}/schema/${list}${schemaParams(opts, cursor)}`,
    workspaceRead(opts.signal),
  );
}

/**
 * The complete schema report: the summary with every page of both lists appended
 * (`next` is null in the result). All pages come from the snapshot of the first one;
 * when the server answers 409 (the snapshot changed and its report is gone) the listing
 * restarts from the first page, at most `attempts` times in all.
 */
export async function schema(
  ds: string,
  opts: SchemaOptions = {},
  attempts = 3,
): Promise<SchemaSummary> {
  for (let attempt = 1; ; attempt++) {
    try {
      const summary = await schemaSummary(ds, opts);
      for (const list of ['classes', 'predicates'] as const) {
        const page = summary[list] as Page<SchemaClass | SchemaPredicate>;
        while (page.next) {
          const more = await schemaPage(ds, list, page.next, opts);
          page.items.push(...more.items);
          page.next = more.next;
        }
      }
      return summary;
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 409) || attempt >= attempts) throw e;
    }
  }
}
