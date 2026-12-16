import type { SparklesResult, Term } from './api';
import { fmtInt } from './format';
import { termKey } from './rdf';

export type Quad = [Term, Term, Term, Term | null];

/** Native graph answers start with default triples and can continue with mixed quads. */
export function graphRows(r: Pick<SparklesResult, 'triples' | 'quads'>): Quad[] {
  if (!r.triples?.length) return r.quads ?? [];
  const rows = r.triples.map(([s, p, o]): Quad => [s, p, o, null]);
  for (const quad of r.quads ?? []) rows.push(quad);
  return rows;
}

export const graphName = (graph: Term | null) => (graph ? termKey(graph) : 'Default graph');

export const RAW_LIMIT = 500;

/** Raw shows the same prefix as the table, including when it crosses into quads. */
export function resultPreview(r: SparklesResult): SparklesResult {
  const remaining = Math.max(0, RAW_LIMIT - (r.triples?.length ?? 0));
  return {
    ...r,
    rows: r.rows?.slice(0, RAW_LIMIT),
    triples: r.triples?.slice(0, RAW_LIMIT),
    quads: r.quads?.slice(0, remaining),
  };
}

const TABLE_FORMATS = [
  { label: 'CSV', accept: 'text/csv', ext: 'csv' },
  { label: 'TSV', accept: 'text/tab-separated-values', ext: 'tsv' },
  { label: 'JSON', accept: 'application/sparql-results+json', ext: 'srj' },
  { label: 'XML', accept: 'application/sparql-results+xml', ext: 'srx' },
];
const DATASET_FORMATS = [
  { label: 'N-Quads', accept: 'application/n-quads', ext: 'nq' },
  { label: 'TriG', accept: 'application/trig', ext: 'trig' },
  { label: 'JSON-LD', accept: 'application/ld+json', ext: 'jsonld' },
];
const GRAPH_FORMATS = [
  ...DATASET_FORMATS,
  { label: 'Turtle (default graph)', accept: 'text/turtle', ext: 'ttl' },
  { label: 'N-Triples (default graph)', accept: 'application/n-triples', ext: 'nt' },
  { label: 'RDF/XML (default graph)', accept: 'application/rdf+xml', ext: 'rdf' },
];

/** Count both parts of a native graph answer against one limit. */
export function resultLength(r: Pick<SparklesResult, 'rows' | 'triples' | 'quads'>): number {
  return r.rows?.length ?? (r.triples?.length ?? 0) + (r.quads?.length ?? 0);
}

// Both comparison and export must account for the actual statements received.
// A default-only prefix cannot establish that the rest of the answer has no named graphs.
export function completeResult(r: Pick<SparklesResult, 'rows' | 'triples' | 'quads' | 'meta'>) {
  const { meta } = r;
  const count = resultLength(r);
  return (
    meta.status !== 'stopped' &&
    !meta.truncated &&
    !meta.describeTruncated &&
    meta.totalRows === count &&
    meta.sentRows === count
  );
}

/** A zero-row prefix says nothing about whether the query matched. ASK has its own truth value. */
export function emptyPreview(r: SparklesResult) {
  return r.queryType !== 'ASK' && resultLength(r) === 0 && !completeResult(r);
}

export function downloadFormats(r: SparklesResult) {
  if (r.queryType !== 'CONSTRUCT' && r.queryType !== 'DESCRIBE') return TABLE_FORMATS;
  return !completeResult(r) || r.quads?.some((q) => q[3] != null) ? DATASET_FORMATS : GRAPH_FORMATS;
}

export function coverage(result: SparklesResult): {
  rows: number;
  truth?: boolean;
  prefixTotal?: number | null;
} {
  const { meta } = result;
  const count = resultLength(result);
  if (result.queryType === 'ASK') return { rows: 0, truth: result.boolean };
  const total = meta.status === 'stopped' || meta.describeTruncated ? null : meta.totalRows;
  return completeResult(result) ? { rows: count } : { rows: count, prefixTotal: total ?? null };
}

export function coverageLabel(c: ReturnType<typeof coverage>) {
  if (c.truth !== undefined) return `ASK ${c.truth}`;
  if (c.prefixTotal === undefined) return `${fmtInt(c.rows)} rows`;
  return `${fmtInt(c.rows)} shown of ${c.prefixTotal == null ? 'unknown total' : fmtInt(c.prefixTotal)}`;
}
