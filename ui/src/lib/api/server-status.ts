import { deploymentPath } from '../deployment';
import type { PollRetry } from '../poll';
import { ApiError, json, request, toError, type BudgetKind } from './client';
import type { DatasetInfo, DatasetType } from './datasets';

export interface WebInstance {
  id: string;
  name: string;
  environment: 'local' | 'staging' | 'prod' | null;
  uiBase: string;
}

export interface ServerInstances {
  reset?: boolean;
  current: WebInstance;
  peers: WebInstance[];
}

export const serverInstances = (signal: AbortSignal) =>
  json<ServerInstances>('/api/v1/server/instances', {
    signal,
    cache: 'no-store',
    onUnauthorized: () => {},
  });

/** Per-request budgets of the server; 0 means unlimited. */
export type Limits = {
  timeoutSeconds: number;
  /** Absent on servers that predate it. */
  updateTimeoutSeconds?: number;
  /** The largest `timeout` a request may ask for; absent on servers that predate it. */
  maxTimeoutSeconds?: number;
  queryMemoryBytes: number;
  /** The serialized body of a SPARQL query response. */
  maxResultBytes: number;
  /** The serialized body of a Graph Store GET; absent on servers that predate it. */
  maxExportBytes?: number;
  maxRows: number;
  /** Rows all the operators of one query produce; absent on servers that predate it. */
  maxRowsProduced?: number;
  /** The default storage quota of a persistent dataset; absent on servers that predate it. */
  maxDatasetBytes?: number;
};

export type ConfigPolicyReason = {
  code: string;
  scope?: string;
};

export type ConfigMethodPolicy = {
  action: string;
  permission: string;
  domain: string;
  owner: 'runtime' | 'config';
  writable: boolean;
  reason: ConfigPolicyReason | null;
};

export type ConfigCapabilities = {
  version: number;
  generation: number;
  lockConfig: boolean;
  owners: Record<string, 'runtime' | 'config'>;
  locked: string[];
  operations: Record<string, ConfigMethodPolicy>;
  serverSettings: Record<string, { methods: Record<string, ConfigMethodPolicy> }>;
  datasetSettings: Record<
    string,
    { layered: boolean; methods: Record<string, ConfigMethodPolicy> }
  >;
};

export type ServerCapabilities = {
  claims?: {
    profiles: number[];
    propose: string;
    resolve: string;
  };
  config?: ConfigCapabilities;
};

export type ServerInfo = {
  /** Absent for anonymous callers of a server with authentication. */
  version?: string;
  startedAt: string;
  uptimeSeconds: number;
  datasets: DatasetInfo[];
  /** Absent on servers that predate budgets, and for anonymous callers with auth. */
  limits?: Limits;
  /** Absent on servers that predate it. */
  readOnly?: boolean;
  /** Configuration domains locked independently of read-only mode. */
  locked?: string[];
  /** Typed operations and configuration write policy discovered from the server. */
  capabilities?: ServerCapabilities;
  /** The MapLibre style of maps (`serve --map-style-url`); null: the bundled basemap. */
  mapStyleUrl?: string | null;
};

/** `GET /api/v1/server/ready` (the same document with status 503 when not ready). */
export type ReadyInfo = {
  status: 'starting' | 'ready' | 'draining' | 'degraded';
  ready: boolean;
  uptimeSeconds: number;
  datasets: {
    name: string;
    type: DatasetType;
    state: 'open' | 'opening' | 'failed';
    ready: boolean;
    generation?: string;
    walBytes: number;
    deltaQuads: number;
    error?: string;
  }[];
};

export type Operation =
  | 'query'
  | 'update'
  | 'gsp'
  | 'upload'
  | 'shacl'
  | 'explain'
  | 'admin'
  | 'other';
export type Outcome =
  | 'ok'
  | 'client_error'
  | 'error'
  | 'timeout'
  | 'cancelled'
  | 'budget'
  | 'rate_limited'
  | 'denied'
  | 'rejected';
export type LimitClass = 'auth' | 'query' | 'update' | 'admin' | 'preauth';

type CacheStats = {
  bytes: number;
  capacityBytes: number;
  entries: number;
  hits: number;
  misses: number;
};

/** `GET /api/v1/server/metrics?format=json`: the metrics registry as JSON. */
export type MetricsSnapshot = {
  formatVersion: 1;
  version: string;
  uptimeSeconds: number;
  ready: boolean;
  processResidentBytes: number | null;
  limits: Limits;
  /** Histogram upper bounds in seconds, without +Inf. */
  bucketBounds: number[];
  /** Requests in progress per operation. */
  active: Record<Operation, number>;
  requests: RequestSeries[];
  datasets: {
    name: string;
    quads: number;
    deltaInserts: number;
    deltaDeletes: number;
    walBytes: number;
    diskBytes: number;
    resultRows: number;
    budgetExceeded: Record<BudgetKind, number> | null;
    /** Requests refused by a rate or concurrency limit, per limit class. */
    rateLimited?: Record<LimitClass, number> | null;
    blockCache: CacheStats;
    resultCache: CacheStats & { enabled: boolean };
  }[];
};

/** Counters of one (dataset, operation) pair. */
export type RequestSeries = {
  /** A dataset name, `$none` (no existing dataset) or `$other` (beyond the label cap). */
  dataset: string;
  operation: Operation;
  outcomes: Record<Outcome, number>;
  count: number;
  sumSeconds: number;
  /** Cumulative counts per histogram bucket; the last (+Inf) equals `count`. */
  buckets: number[];
  responseBytes: number;
};

export async function ping(signal?: AbortSignal, retry?: PollRetry): Promise<string> {
  const res = await request('/api/v1/server/live', { signal, retry, cache: 'no-store' });
  return res.text();
}

export const serverInfo = (retry?: PollRetry) => json<ServerInfo>('/api/v1/server', { retry });

let serverInfoCache: { at: number; info: Promise<ServerInfo> } | null = null;

/**
 * `GET /api/v1/server` for callers that need only its settled parts (read-only mode, the map
 * style): one request serves every caller for `maxAgeMs`. With 0 it always asks the server,
 * and the answer replaces the one later callers share.
 */
export function cachedServerInfo(maxAgeMs = 60_000): Promise<ServerInfo> {
  if (!serverInfoCache || maxAgeMs <= 0 || Date.now() - serverInfoCache.at > maxAgeMs) {
    const info = serverInfo();
    serverInfoCache = { at: Date.now(), info };
    info.catch(() => {
      if (serverInfoCache?.info === info) serverInfoCache = null;
    });
  }
  return serverInfoCache.info;
}

/** Readiness; resolves with the document for `503` (not ready) as well. */
export async function ready(signal?: AbortSignal): Promise<ReadyInfo> {
  let res: Response;
  try {
    res = await fetch(deploymentPath('/api/v1/server/ready'), { signal, cache: 'no-store' });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'Cannot reach the Sparkles server', {
      detail: String(e),
    });
  }
  if (res.status !== 200 && res.status !== 503) throw await toError(res);
  return (await res.json()) as ReadyInfo;
}

/** The metrics registry as JSON (`404` when the server runs with `--no-metrics`). */
export const metricsSnapshot = (signal?: AbortSignal, retry?: PollRetry) =>
  json<MetricsSnapshot>('/api/v1/server/metrics?format=json', {
    signal,
    retry,
    cache: 'no-store',
  });
