import { enc, json, jsonBody, workspaceRead } from './client';
import type { Term } from './query-results';
import type { SchemaClass, SchemaPredicate, SchemaSnapshot, SchemaSummary } from './schema';
import type { QueryOptions } from './sparql';

/** What a facet counts by: ranges of numbers, ranges of years, or the frequent values. */
export type FacetKind = 'numeric' | 'date' | 'values';

/** The set `POST /api/v1/datasets/{ds}/graph/facets` counts. */
export type FacetSetSpec =
  | { class: string }
  | { nodes: string[] }
  | { query: string; variable: string };

export type FacetSpec = {
  property: string;
  bins?: number;
  top?: number;
  kind?: FacetKind;
  /** The edges of an earlier answer's ranges, kept as they are. */
  edges?: number[];
  /** The values of an earlier answer's bar list. */
  bars?: Term[];
};

/** A brush: `[from, to)`, in whole years for a date facet, or values of a bar list. */
export type FacetFilter =
  | { property: string; range: [number, number]; kind?: 'numeric' | 'date' }
  | { property: string; values: Term[] };

export type FacetsRequest = {
  within: FacetSetSpec;
  facets?: FacetSpec[];
  filters?: FacetFilter[];
  candidates?: boolean;
  at?: string;
};

export type FacetBin = { from: number; to: number; count: number };

export type FacetAnswer = {
  /** UI-only refinement of a short year histogram. */
  months?: FacetBin[];
  property: string;
  kind?: FacetKind;
  bins?: FacetBin[];
  values?: { value: Term; count: number; label?: string }[];
  other?: number;
  missing?: number;
  /** A facet over its budget, while the others stay. */
  error?: { budget: string; message: string };
};

export type FacetsAnswer = {
  commit: number;
  size: number;
  matching: number;
  facets: FacetAnswer[];
  candidates?: { property: string; share: number; kind: FacetKind }[];
  truncated: boolean;
};

/** `POST /api/v1/datasets/{ds}/graph/facets`, on the branch of a `ds@branch` target. */
export function graphFacets(
  target: string,
  req: FacetsRequest,
  signal?: AbortSignal,
  opts: Pick<QueryOptions, 'reasoning' | 'reasoningProfile'> = {},
) {
  const at = target.indexOf('@');
  const p = new URLSearchParams();
  if (at >= 0) p.set('branch', target.slice(at + 1));
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  if (opts.reasoningProfile && (opts.reasoning === 'demand' || opts.reasoning === 'auto'))
    p.set('reasoningProfile', opts.reasoningProfile);
  const q = p.size ? `?${p}` : '';
  const name = at < 0 ? target : target.slice(0, at);
  return json<FacetsAnswer>(`/api/v1/datasets/${enc(name)}/graph/facets${q}`, {
    ...jsonBody(req),
    ...workspaceRead(signal),
  });
}

/** One difference of a field between two reports: a value, or members of a list. */
export type SchemaChange =
  | { path: string; from: unknown; to: unknown }
  | { path: string; added: unknown[]; removed: unknown[] };

export type SchemaEntryChanges<T> = {
  added: T[];
  removed: T[];
  changed: { iri: string; changes: SchemaChange[] }[];
};

/** `GET /api/v1/datasets/{ds}/schema/diff`: what changed from the report of one state to another's. */
export type SchemaDiff = {
  diffFormat: number;
  from: SchemaSnapshot;
  to: SchemaSnapshot;
  selection: SchemaSummary['selection'];
  counts: {
    classesAdded: number;
    classesRemoved: number;
    classesChanged: number;
    predicatesAdded: number;
    predicatesRemoved: number;
    predicatesChanged: number;
  };
  /** Changes of the totals, the hierarchy and the ontology headers. */
  report: SchemaChange[];
  classes: SchemaEntryChanges<SchemaClass>;
  predicates: SchemaEntryChanges<SchemaPredicate>;
};

export type SchemaDiffOptions = {
  /** The earlier state: `42`, `commit:42`, `time:<RFC 3339>` or `snapshot:NAME`. */
  from: string;
  /** The later state (default: the head). */
  to?: string;
  graph?: string;
  reasoning?: boolean;
  signal?: AbortSignal;
};

/** The URL of a schema diff request. */
export function schemaDiffPath(ds: string, opts: SchemaDiffOptions): string {
  const p = new URLSearchParams();
  p.set('from', opts.from);
  if (opts.to) p.set('to', opts.to);
  if (opts.graph && opts.graph !== 'default') p.set('graph', opts.graph);
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  return `/api/v1/datasets/${enc(ds)}/schema/diff?${p.toString()}`;
}

export const schemaDiff = (ds: string, opts: SchemaDiffOptions) =>
  json<SchemaDiff>(schemaDiffPath(ds, opts), {
    ...workspaceRead(opts.signal),
    cache: 'no-store',
  });
