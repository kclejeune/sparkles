import type { PollRetry } from '../poll';
import { enc, json, workspaceRead } from './client';
import type { Task } from './tasks';

export type GeoState = 'ready' | 'building' | 'failed' | 'over-budget';

export type GeoConfig = {
  /** Serialization predicates; default geo:asWKT, geo:asGeoJSON, geo:hasSerialization. */
  predicates?: string[];
  /** Default geo:hasDefaultGeometry, geo:hasGeometry. */
  featureLinks?: string[];
  graphs?: { include?: 'all' | string[]; exclude?: string[] };
  /** Index W3C Basic Geo latitude/longitude pairs as points; default false. */
  wgs84?: boolean;
  /** Default false: the topological geo: properties also match derived triples (query rewrite). */
  queryRewrite?: boolean;
  /** Default "geodesic". */
  distance?: 'geodesic' | 'haversine';
  maxGeometryBytes?: number;
  maxVertices?: number;
  formatVersion?: number;
};

export type GeoStatus = {
  enabled: true;
  state: GeoState;
  progress?: number;
  /** What went wrong: `index-failed` or `over-budget`. */
  code?: string;
  message?: string;
  /** The generation the base was built for. */
  generation: string;
  /** The commit of the snapshot the status describes. */
  commit: number;
  /** `wgs84`: the rows (of the three) that are W3C Basic Geo points, when any. */
  rows: { base: number; overlay: number; tail: number; wgs84?: number };
  /** Distinct parsed geometries. */
  literals: number;
  skipped: {
    malformed: number;
    unknownCrs: number;
    tooLarge: number;
    empty: number;
  };
  /** Literals per CRS IRI. */
  crs: Record<string, number>;
  /** `mappedBytes`: index files read in place (not counted against the budget). */
  memory: {
    treeBytes: number;
    geometryBytes: number;
    overlayBytes: number;
    budgetBytes: number;
    mappedBytes?: number;
  };
  config: GeoConfig;
  formatVersion: number;
  lastBuild?: { at: string; ms: number; rows: number };
  /** The index files of the base (persistent stores); `opened`: read, not built. */
  files?: { bytes: number; opened: boolean };
};

/**
 * `GET /api/v1/datasets/{ds}/indexes/geo`: the spatial index status, or null when the index is disabled for
 * the dataset. Throws an ApiError with status 501 on servers built without GeoSPARQL.
 */
export async function geoStatus(
  ds: string,
  signal?: AbortSignal,
  retry?: PollRetry,
): Promise<GeoStatus | null> {
  const body = await json<GeoStatus | { enabled: false }>(
    `/api/v1/datasets/${enc(ds)}/indexes/geo`,
    {
      signal,
      retry,
      cache: 'no-store',
    },
  );
  return body && body.enabled ? body : null;
}

/** Enable or reconfigure the spatial index; the index is built by the returned task. */
export const geoConfigure = (ds: string, config: GeoConfig = {}) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/indexes/geo`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(config),
  });

/** Disable the spatial index (removes geo.json). */
export const geoDisable = (ds: string) =>
  json<unknown>(`/api/v1/datasets/${enc(ds)}/indexes/geo`, { method: 'DELETE' });

/** Rebuild the index from the current data (`409` while a build runs). */
export const geoRebuild = (ds: string) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/indexes/geo/rebuild`, { method: 'POST' });

/** A GeoJSON geometry in CRS84 (longitude, latitude). */
export type GeoJsonGeometry = {
  type: string;
  coordinates?: unknown;
  geometries?: GeoJsonGeometry[];
};

/** An indexed geometry of `GET /{ds}/geo`; `id` is the row's subject. */
export type GeoFeature = {
  type: 'Feature';
  id: string;
  geometry: GeoJsonGeometry;
  properties: {
    subject: string;
    feature?: string;
    graph: string | null;
    predicate: string;
  };
};

export type GeoFeatureCollection = {
  type: 'FeatureCollection';
  features: GeoFeature[];
  /** More geometries meet the box than `limit`. */
  truncated: boolean;
};

export type GeoBoxQuery = {
  /** [minLon, minLat, maxLon, maxLat] in degrees. */
  bbox: [number, number, number, number];
  graph?: string;
  predicate?: string;
  /** Default 5,000, at most 50,000. */
  limit?: number;
  /** Simplification tolerance in degrees; default the box width / 1024. */
  tolerance?: number;
};

/** `GET /{ds}/geo`: the indexed geometries meeting a box, simplified for its scale. */
export function geoBox(ds: string, q: GeoBoxQuery, signal?: AbortSignal) {
  const p = new URLSearchParams({ bbox: q.bbox.join(',') });
  if (q.graph) p.set('graph', q.graph);
  if (q.predicate) p.set('predicate', q.predicate);
  if (q.limit != null) p.set('limit', String(q.limit));
  if (q.tolerance != null) p.set('tolerance', String(q.tolerance));
  return json<GeoFeatureCollection>(`/api/v1/datasets/${enc(ds)}/search/geo?${p}`, { signal });
}

/** One literal's outcome of `POST /api/v1/tools/geo/convert`. */
export type GeoConverted = { geometry: GeoJsonGeometry } | { error: string };

/** `POST /api/v1/tools/geo/convert`: geometry literals as CRS84 GeoJSON, in order. */
export const geoConvert = (literals: { value: string; datatype: string }[], signal?: AbortSignal) =>
  json<{ results: GeoConverted[] }>(`/api/v1/tools/geo/convert`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ literals }),
    ...workspaceRead(signal),
  });
