import type { Level } from '../auth';
import type { PollRetry } from '../poll';
import { enc, json, jsonBody, workspaceRead, type ApiRequestInit } from './client';
import type { DatasetOrigin } from './clone';
import type { ReasoningStatus, ReasonProfile } from './reasoning';
import type { GeoState, GeoStatus } from './spatial';
import type { Task } from './tasks';
import type { TextConfig, TextState } from './text';

export type DatasetType = 'persistent' | 'mem';

export type DatasetInfo = {
  name: string;
  type: DatasetType;
  endpoints: {
    query: string;
    update: string;
    gsp: string;
    upload: string;
    shacl?: string;
    shex?: string;
  };
  quads: number;
  reasoning: null | {
    profile: string;
    inferred: number;
    at: string;
    /** Commit the inferences were materialized at (null: unknown). */
    commit?: number | null;
    /** null: freshness unknown (legacy status). */
    stale?: boolean | null;
    commitsSince?: number | null;
  };
  /** RDFS on read, null when the dataset has none; absent on servers that predate it. */
  rdfs?: null | { source: 'upload' | 'graph'; graph?: string };
  /** Clones: the source dataset id and commit this dataset was copied from. */
  forkedFrom?: { id: string; seq: number };
  /** Clones: the source and when the copy was made (`origin.json`). */
  origin?: DatasetOrigin;
  /** Dataset id (a UUID created with the dataset); absent on servers that predate commits. */
  id?: string;
  /** Head commit sequence number. */
  head?: number;
  /** Timestamp of the head commit. */
  modified?: string;
  /** Full-text index summary (null: disabled; absent: server without the field). */
  text?: { state: TextState; docs: number } | null;
  /** Spatial index summary: state and indexed rows (null: disabled; absent: server without the field). */
  geo?: { state: GeoState; rows: number } | null;
  /** The caller's level on the dataset; absent without auth (then everything goes). */
  access?: Level;
  /** The number of branches, `main` included; absent on servers without branches. */
  branches?: number;
  /**
   * The operator started the server with the dataset (`--loc`, `--mem`), so it cannot be
   * deleted through the API; absent on servers that predate it.
   */
  declared?: boolean;
};

/** Why a declared dataset offers no delete. */
export const DECLARED_TEXT =
  "The operator declared this dataset in the server's configuration. It is removed there, not here.";

/** `GET /api/v1/datasets/{ds}/settings/quota`: a dataset's storage quota and the bytes it uses. */
export type DatasetQuota = {
  /** The quota in effect; null when unlimited. */
  maxBytes: number | null;
  /** `dataset`: set on the dataset; `default`: the server's `--max-dataset-mb`. */
  source: 'dataset' | 'default';
  defaultMaxBytes: number | null;
  usedBytes: number;
};

/** The settings of a dataset's automatic compaction (`0` turns a size, idle or age trigger off). */
export type CompactionPolicy = {
  enabled: boolean;
  minDeltaQuads: number;
  deltaRatio: number;
  maxDeltaQuads: number;
  maxDeltaMb: number;
  maxWalMb: number;
  idleSeconds: number;
  maxAgeSeconds: number;
  minIntervalSeconds: number;
  /** Whether a compaction may rewrite only the index blocks its delta touches. */
  partial: 'auto' | 'off' | 'always';
};

/** How DESCRIBE describes a resource: `cbd`, `scbd` or `outgoing`. */
export type DescribeMode = 'cbd' | 'scbd' | 'outgoing';

/** The options of a dataset's DESCRIBE setting (`null` limits: none). */
export type DescribeOptions = {
  mode: DescribeMode;
  labels: boolean;
  reifiers: boolean;
  maxTriples: number | null;
  maxDepth: number | null;
};

/** `GET /api/v1/datasets/{ds}/settings/describe`: the options in force, and whether the dataset sets them. */
export type DescribeSetting = DescribeOptions & {
  source: 'default' | 'dataset';
  modes: DescribeMode[];
};

/** `GET /api/v1/datasets/{ds}/settings/compaction`: what automatic compaction sees of a dataset, and does. */
export type CompactionStatus = {
  dataset: string;
  /** Effective: the server's switch, the dataset's own and a writable server. */
  enabled: boolean;
  /** False under `--no-auto-compact`. */
  serverEnabled: boolean;
  policy: CompactionPolicy;
  /** The settings the dataset overrides (its `compaction.json`). */
  own: Partial<CompactionPolicy>;
  state: 'off' | 'idle' | 'due' | 'deferred' | 'running';
  trigger?: string;
  triggerKind?: 'max-delta' | 'ratio' | 'delta-bytes' | 'wal-bytes' | 'idle' | 'age';
  /** Why a due compaction waits (`min-interval`, `backup`, `history`, `disk`, …). */
  deferred?: string;
  deferredDetail?: string;
  task?: string;
  measures: {
    generation: string;
    baseQuads: number;
    deltaQuads: number;
    deltaBytes: number;
    walBytes: number;
    idleSeconds: number | null;
    oldestChangeSeconds: number | null;
    /** The delta size at which the relative trigger fires. */
    threshold: number;
  };
  last?: {
    automatic: boolean;
    trigger?: string;
    startedAt: string;
    finishedAt: string;
    seconds: number;
    outcome: 'done' | 'failed' | 'abandoned' | 'cancelled';
    generation?: string;
    lockMs?: number;
    buildMs?: number;
    caughtUpCommits?: number;
    /** `partial` when the compaction rewrote only the blocks its delta touched. */
    mode?: 'full' | 'partial';
    blocksRewritten?: number;
    blocksCopied?: number;
    /** Why a compaction that could have been partial rewrote everything. */
    fullReason?: string;
    error?: string;
  };
  automaticRuns: number;
  failures: number;
};

/** `GET /api/v1/datasets/{ds}/tiering`: what the server has moved of a dataset's index to its bucket. */
export type TieringStatus = {
  dataset: string;
  /** False on a server without `--segment-tier-config`. */
  configured: boolean;
  state: 'off' | 'blocked' | 'idle' | 'pending' | 'deferred' | 'running';
  /** Why nothing can move (`memory`, `format`, `linked`, `runs`, …). */
  blocker?: string;
  /** Why a transfer waits (`backoff`, `compaction`, `slots`, …). */
  deferred?: string;
  deferredDetail?: string;
  task?: string;
  generation?: string;
  tieredRanges: number;
  tieredBytes: number;
  /** Local ranges that can move. */
  pendingRanges: number;
  pendingBytes: number;
  /** Local ranges larger than the segment cache, which stay local. */
  oversizedRanges: number;
  oversizedBytes: number;
  failures: number;
  last?: {
    startedAt: string;
    finishedAt: string;
    seconds: number;
    outcome: 'done' | 'superseded' | 'cancelled' | 'failed';
    ranges: number;
    bytes: number;
    error?: string;
  };
  /** The cache that all datasets share, for a server admin only. */
  cache?: {
    backend: string;
    capacityBytes: number;
    usedBytes: number;
    reservedBytes: number;
    files: number;
    fills: number;
    cancelled: number;
    failed: number;
  };
};

export type DatasetStats = {
  name: string;
  quads: number;
  baseQuads: number;
  deltaInserts: number;
  deltaDeletes: number;
  terms: number;
  graphs: { name: string | null; quads: number }[];
  predicates: {
    iri: string;
    count: number;
    distinctSubjects: number;
    distinctObjects: number;
  }[];
  classes: { iri: string; instances: number }[];
  diskBytes: number;
  /** Storage quota of a persistent dataset (null in memory); absent on servers that predate it. */
  quota?: DatasetQuota | null;
  /** Decoded-block cache. */
  cache: { entries: number; bytes: number; hits: number; misses: number };
  /** Query (sub)result cache; absent on servers that predate it. */
  resultCache?: {
    enabled: boolean;
    entries: number;
    bytes: number;
    hits: number;
    misses: number;
  };
  /** Reasoning status; absent on servers that predate it. */
  reasoning?: ReasoningStatus | null;
  /** Spatial index status (null: disabled); absent on servers that predate it. */
  geo?: GeoStatus | null;
  /** Automatic compaction; absent on servers that predate it. */
  compaction?: CompactionStatus;
  /** The commit the statistics describe; absent on servers that predate it. */
  commit?: number;
  /** The selector of a past state (`commit:42`), or null at the head. */
  at?: string | null;
  history?: {
    bytes: number;
    generations: number;
    snapshots: number;
    oldestReconstructable: number | null;
  };
};

export async function listDatasets(
  retry?: PollRetry,
  requestOptions: Pick<ApiRequestInit, 'signal' | 'onUnauthorized'> = {},
): Promise<DatasetInfo[]> {
  const body = await json<{ datasets: DatasetInfo[] }>('/api/v1/datasets', {
    retry,
    ...requestOptions,
  });
  return body?.datasets ?? [];
}

export const getDataset = (
  ds: string,
  requestOptions: Pick<ApiRequestInit, 'signal' | 'onUnauthorized'> = {},
) => json<DatasetInfo>(`/api/v1/datasets/${enc(ds)}`, { cache: 'no-store', ...requestOptions });

/** `POST /api/v1/datasets`; `text` enables full-text search on the new dataset. */
export const createDataset = (
  dbName: string,
  dbType: DatasetType,
  opts: { text?: boolean | TextConfig } = {},
  requestOptions: Pick<ApiRequestInit, 'signal' | 'onUnauthorized' | 'beforeSend'> = {},
) =>
  json<DatasetInfo>('/api/v1/datasets', {
    ...jsonBody({ dbName, dbType, ...opts }),
    ...requestOptions,
  });

export const deleteDataset = (ds: string) =>
  json<unknown>(`/api/v1/datasets/${enc(ds)}`, { method: 'DELETE' });

/** `GET /api/v1/datasets/{ds}/stats`, of the state `at` selects when given. */
export const datasetStats = (
  ds: string,
  at?: string,
  signal?: AbortSignal,
  retry?: PollRetry,
  onUnauthorized?: () => void,
) =>
  json<DatasetStats>(`/api/v1/datasets/${enc(ds)}/stats${at ? `?at=${enc(at)}` : ''}`, {
    ...workspaceRead(signal),
    ...(onUnauthorized ? { onUnauthorized } : {}),
    retry,
  });

export const compact = (ds: string, beforeSend?: () => void) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/compact`, { method: 'POST', beforeSend });

/** `GET /api/v1/datasets/{ds}/settings/compaction`. */
export const compactionStatus = (ds: string, signal?: AbortSignal, retry?: PollRetry) =>
  json<CompactionStatus>(`/api/v1/datasets/${enc(ds)}/settings/compaction`, {
    signal,
    retry,
    cache: 'no-store',
  });

/** `GET /api/v1/datasets/{ds}/tiering`. */
export const tieringStatus = (ds: string, signal?: AbortSignal, retry?: PollRetry) =>
  json<TieringStatus>(`/api/v1/datasets/${enc(ds)}/tiering`, { signal, retry, cache: 'no-store' });

/** Replace the dataset's own compaction settings (`PUT /api/v1/datasets/{ds}/settings/compaction`). */
export const setCompaction = (ds: string, own: Partial<CompactionPolicy>) =>
  json<CompactionStatus>(`/api/v1/datasets/${enc(ds)}/settings/compaction`, {
    ...jsonBody(own),
    method: 'PUT',
  });

/** `GET /api/v1/datasets/{ds}/settings/describe`. */
export const describeSetting = (ds: string) =>
  json<DescribeSetting>(`/api/v1/datasets/${enc(ds)}/settings/describe`, { cache: 'no-store' });

/** Replace the dataset's DESCRIBE setting (`PUT /api/v1/datasets/{ds}/settings/describe`). */
export const setDescribeSetting = (ds: string, o: DescribeOptions) =>
  json<DescribeSetting>(`/api/v1/datasets/${enc(ds)}/settings/describe`, {
    ...jsonBody(o),
    method: 'PUT',
  });

/** Back to the server's defaults (`DELETE /api/v1/datasets/{ds}/settings/describe`). */
export const clearDescribeSetting = (ds: string) =>
  json<DescribeSetting>(`/api/v1/datasets/${enc(ds)}/settings/describe`, { method: 'DELETE' });

export const backup = (ds: string) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/dumps`, { method: 'POST' });

export type ReasonInputs = {
  dataGraphs: string[];
  ontologyGraphs: string[];
  imports: 'none' | 'dataset' | 'fetch';
  locationMapping?: unknown[];
  skipImports?: string[];
  maxImports?: number;
  invalid?: boolean;
};
export const reason = (ds: string, profile: ReasonProfile, rules?: string, inputs?: ReasonInputs) =>
  json<Task>(
    `/api/v1/datasets/${enc(ds)}/reasoning`,
    jsonBody({
      profile,
      rules: profile === 'rules' ? rules : undefined,
      ...inputs,
      invalid: undefined,
    }),
  );

/** Drop the dataset's cached query results (`POST /api/v1/datasets/{ds}/cache/evictions`). */
export const clearResultCache = (ds: string) =>
  json<{ cleared: number; bytes: number }>(`/api/v1/datasets/${enc(ds)}/cache/evictions`, {
    method: 'POST',
  });

export const dropInferences = (ds: string) =>
  json<unknown>(`/api/v1/datasets/${enc(ds)}/reasoning`, { method: 'DELETE' });

export async function prefixes(ds: string): Promise<Record<string, string>> {
  const body = await json<{ prefixes: Record<string, string> }>(
    `/api/v1/datasets/${enc(ds)}/settings/prefixes`,
  );
  return body?.prefixes ?? {};
}
