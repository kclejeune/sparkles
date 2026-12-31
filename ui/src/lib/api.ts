// Typed client for the Sparkles HTTP API (see docs/API.md — the source of truth).
import { deploymentPath } from './deployment';

import { boundedDownload, readPreview, RESULT_BYTES, type Preview } from './query-stream';
import type { PollRetry } from './poll';
import { parsePoints, type Projection } from './embedding';
import { CSRF_HEADER, needsCsrf, type Level } from './auth';
import { fmtBytes, fmtInt } from './format';
import { branchPath, MAIN, splitTarget } from './branches';
import { downloadFormats, resultLength } from './query-result';
import type { CommitGraphPage } from './commit-graph';
import type { GateVerdict } from './merge-gate';
import { cloneBody, type CloneMethod, type CloneOptions } from './clone';
import { confirmedUpload, mappingPart, patchType, tableParams } from './upload';
import type { UploadDestination, UploadRevision } from './upload';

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
export type BudgetKind =
  | 'rows'
  | 'memory'
  | 'result-bytes'
  | 'decompressed-bytes'
  | 'outbound-bytes'
  | 'rows-produced'
  | 'dataset-bytes';

type CacheStats = {
  bytes: number;
  capacityBytes: number;
  entries: number;
  hits: number;
  misses: number;
};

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

export type TaskKind =
  | 'compact'
  | 'backup'
  | 'reason'
  | 'load'
  | 'clone'
  | 'export'
  | 'text-rebuild'
  | 'geo-index'
  | 'vector-index'
  | 'backup-create'
  | 'backup-restore'
  | 'backup-copy'
  | 'backup-verify'
  | 'backup-gc'
  | 'graphrag'
  | 'backup-policy'
  | 'vector-projection'
  | 'view-build'
  | 'algo-run'
  | 'algo-view'
  | 'backfill'
  | 'introduced'
  | 'source-load'
  | 'source-check'
  | 'source-fetch'
  | 'source-mirror';
/** `queued`: waiting for a task slot; `cancelled`: stopped by `POST /api/v1/server/tasks/{id}/cancel`. */
export type TaskState = 'queued' | 'running' | 'done' | 'failed' | 'cancelled';
export type Task = {
  id: string;
  kind: TaskKind;
  /** The dataset the task works on; `""` for server-scoped tasks (repository verify, GC, policy runs). */
  dataset: string;
  /** The dataset a task creates (clone, restore), or the backup, repository or policy it works on. */
  target?: string;
  state: TaskState;
  startedAt: string;
  finishedAt?: string;
  message?: string;
  progress?: number;
  /** The step a running task is in, such as `indexing` or `uploading`. */
  phase?: string;
  /** The predicted time to the end of a running task, absent while there is none. */
  estimatedRemainingMs?: number;
  /** `POST /api/v1/server/tasks/{id}/cancel` may stop it; absent on servers that predate cancellation. */
  cancellable?: boolean;
  /** What a running load reads (`files`, `fileCount`, `filesDone`), or the typed result of a finished task (a backup summary, verify or GC report, policy run). */
  detail?: unknown;
};

export type Term =
  | { type: 'uri'; value: string }
  | { type: 'bnode'; value: string }
  | {
      type: 'literal';
      value: string;
      datatype?: string;
      'xml:lang'?: string;
      'its:dir'?: 'ltr' | 'rtl';
    }
  | { type: 'triple'; value: { subject: Term; predicate: Term; object: Term } };

export type PlanNode = {
  /** On the root only: 2 for a plan deeper than 256 levels, whose nodes have no `id`. Absent in format 1. */
  planFormat?: number;
  operator: string;
  description: string;
  columns: string[];
  sortedOn: string[];
  estimatedRows: number;
  estimatedCost: number;
  actualRows: number;
  timeMs: number;
  cached: boolean;
  children: PlanNode[];
  /** Operator counters (spatial operators: candidates, refined, matched, treeNodesVisited, index, fallback; expressions per distinct value: exprCacheHits, exprCacheMisses, exprCacheSkipped). */
  counters?: Record<string, number | string | boolean>;
  /** Notes about the plan (root only). */
  warnings?: PlanWarning[];
  /** The node id, the path of child indexes from the root (`0.1.2`). */
  id?: string;
  /** Why the node did not run. */
  skipped?: string;
  /** A `LIMIT`, `ASK` or `EXISTS` stopped it once it had enough rows. */
  stoppedEarly?: boolean;
  /** `false` when a failure cut its counts short. */
  complete?: boolean;
  /** How often it ran, when more than once. */
  runs?: number;
  /** Filters a range scan or index join applies itself. */
  pushedFilters?: string[];
  /** The estimate is a constant guess (`SERVICE`). */
  estimateGuessed?: boolean;
  /** The triple patterns and paths of the query the node reads, in query order (U04 §11.3). */
  patterns?: { s: string; p: string; o: string; graph?: string; occurrence: number }[];
  /** On a filter, the query variables its expression reads. */
  filterVars?: string[];
  /** On a join, the query variables it joins on. */
  joinVars?: string[];
  /** From a streamed plan: whether the operator materializes its input, and why. */
  materializes?: boolean;
  reason?: string | null;
};

/** A node of a streamed plan (`meta.plan` of a streamed result). */
export type CursorPlan = {
  /** On the root only: 2 for a plan deeper than 256 levels, whose nodes have no `id`. Absent in format 1. */
  planFormat?: number;
  id?: string;
  operator: PlanNode;
  materializes: boolean;
  fullInputBeforeOutput: boolean;
  growingState: boolean;
  complete: boolean;
  reason?: string | null;
  children: CursorPlan[];
};

/** `geo-not-pushed`, `geo-index-building`, `geo-not-built`, … */
export type PlanWarning = { code: string; message: string };

export type Timing = {
  parseMs: number;
  planMs: number;
  execMs: number;
  serializeMs: number;
  totalMs: number;
};

export type QueryType = 'SELECT' | 'ASK' | 'CONSTRUCT' | 'DESCRIBE';

export type SparklesResult = {
  queryType: QueryType;
  vars?: string[];
  rows?: (Term | null)[][];
  boolean?: boolean;
  triples?: [Term, Term, Term][];
  /** Statements following `triples` in wire order. A null graph denotes the default graph. */
  quads?: [Term, Term, Term, Term | null][];
  meta: {
    /**
     * The answer's row count, or null when the server streamed it and stopped after
     * `sentRows` rows (`status: 'stopped'`), so that there may be more.
     */
    totalRows: number | null;
    sentRows: number;
    /** The browser retained only complete rows up to its own limit. */
    truncated?: 'rows' | 'bytes';
    describeTruncated?: boolean;
    /** Present on a streamed answer: whether the server produced every row. */
    status?: 'complete' | 'stopped';
    timing: Timing;
    plan: PlanNode;
    /** Peak estimated memory of intermediate results; absent on older servers. */
    memory?: { peakBytes: number };
    /** The commit the query read (absent on servers that predate commits). */
    commit?: number;
    datasetId?: string;
    /**
     * The read receipt of a query with `receipt`, for `answeredRead` to check. A server
     * that predates receipts sends none. A browser cutoff can drop trailing metadata.
     */
    readReceipt?: unknown;
    /** The truncated browser preview does not contain the requested read receipt. */
    missingPreviewReceipt?: boolean;
    /** Sparkles-Graph-Scope binds the union setting and the selected graphs to this run. */
    graphScope?: string;
  };
  /** From the `Sparkles-Inferences` header: the result used outdated inferences. */
  inferences?: InferencesNotice;
  /** From the `Sparkles-Reasoning` header: what query-time reasoning derived. */
  derivation?: Derivation;
  /** From the `Sparkles-At` headers: the state a query with `at` read. */
  at?: AtInfo;
};

export type ExplainResult = { algebra: string; plan: PlanNode };

export type ReasonProfile = 'rdfs' | 'owl-rl' | 'rules';

/** A budget a request exceeded (the body of a `507`). */
export type Budget = { kind: BudgetKind; limit: number; requested: number };

type ApiErrorExtra = {
  detail?: string;
  line?: number;
  column?: number;
  requestId?: string;
  budget?: Budget;
  /** the machine-readable error code of bodies that have one (`syntax`, `bad-request` …) */
  code?: string;
  /** the whole JSON body (a merge's conflict report) */
  body?: Record<string, unknown>;
};

/** Error shape for non-2xx responses: `{ error, detail?, line?, column? }`. */
export class ApiError extends Error {
  /** Serving identity for error responses that carry a dry-run report. */
  headers?: Headers;
  status: number;
  detail?: string;
  line?: number;
  column?: number;
  /** The server's `X-Request-Id` for this request, to find it in the server log. */
  requestId?: string;
  budget?: Budget;
  code?: string;
  /** The whole JSON error body. */
  body?: Record<string, unknown>;
  constructor(status: number, message: string, extra: ApiErrorExtra = {}) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.detail = extra.detail;
    this.line = extra.line;
    this.column = extra.column;
    this.requestId = extra.requestId;
    this.budget = extra.budget;
    this.code = extra.code;
    this.body = extra.body;
  }
}

/**
 * Whether `e` says that the server has no such route, as an older server or a build without
 * the feature answers. Any other failure says nothing about the feature.
 */
export const routeMissing = (e: unknown): boolean =>
  e instanceof ApiError && [404, 405, 501].includes(e.status);

function budgetOf(body: Record<string, unknown>): Budget | undefined {
  const kind = body.budget;
  if (
    kind !== 'rows' &&
    kind !== 'memory' &&
    kind !== 'result-bytes' &&
    kind !== 'decompressed-bytes' &&
    kind !== 'outbound-bytes' &&
    kind !== 'rows-produced' &&
    kind !== 'dataset-bytes'
  )
    return undefined;
  return {
    kind,
    limit: Number(body.limit ?? 0),
    requested: Number(body.requested ?? 0),
  };
}

/** What to do about an exceeded budget, in plain words. */
export function budgetHint(b: Budget): string {
  switch (b.kind) {
    case 'result-bytes':
      return `Result too large (limit ${fmtBytes(b.limit)}). Add a LIMIT or narrow the query.`;
    case 'memory':
      return `The query needs too much memory (limit ${fmtBytes(b.limit)}). Narrow the query or make its patterns more selective.`;
    case 'rows':
      return `An intermediate result is too large (limit ${fmtInt(b.limit)} rows). Narrow the query.`;
    case 'decompressed-bytes':
      return `The request body is too large once decompressed (limit ${fmtBytes(b.limit)}). Send less data per request.`;
    case 'outbound-bytes':
      return `SERVICE calls and LOADs downloaded too much in total (limit ${fmtBytes(b.limit)}). Fetch less remote data per request.`;
    case 'rows-produced':
      return `The query does too much work (limit ${fmtInt(b.limit)} rows produced). Narrow the query or make its patterns more selective.`;
    case 'dataset-bytes':
      return `The write would take the dataset over its storage quota (${fmtBytes(b.limit)}). Delete data, compact the dataset, or ask an administrator for a larger quota.`;
  }
}

export const SPARKLES_JSON = 'application/x-sparkles+json';

const enc = encodeURIComponent;

async function toError(res: Response, maxBytes?: number): Promise<ApiError> {
  const requestId = res.headers.get('X-Request-Id') ?? undefined;
  let text = '';
  try {
    text = maxBytes == null ? await res.text() : await boundedText(res, maxBytes);
  } catch (e) {
    if (maxBytes != null) throw e;
    /* ignore */
  }
  try {
    const body = JSON.parse(text);
    if (body && typeof body.error === 'string') {
      return new ApiError(res.status, body.error, {
        detail: body.detail,
        line: body.line,
        column: body.column,
        requestId,
        budget: budgetOf(body),
        code: typeof body.code === 'string' ? body.code : undefined,
        body,
      });
    }
    // a refused GraphQL request answers with the errors of a GraphQL response
    const first = Array.isArray(body?.errors) ? body.errors[0] : undefined;
    if (typeof first?.message === 'string')
      return new ApiError(res.status, first.message, {
        line: first.locations?.[0]?.line,
        column: first.locations?.[0]?.column,
        requestId,
        code: typeof first.extensions?.code === 'string' ? first.extensions.code : undefined,
        body,
      });
  } catch {
    /* not JSON */
  }
  const fallback = text.trim().slice(0, 500) || res.statusText || 'Request failed';
  return new ApiError(res.status, `${res.status} ${fallback}`, { requestId });
}

/**
 * How requests authenticate: the CSRF token of the session, what a 401 does, and the first
 * load of the caller (`/api/v1/auth/me`, which brings the CSRF token).
 */
const authHooks: {
  csrf: () => string | undefined;
  unauthorized: () => Promise<void> | void;
  tenure?: () => AbortSignal;
  ready: () => Promise<void>;
} = {
  csrf: () => undefined,
  unauthorized: () => {},
  ready: async () => {},
};

export function setAuthHooks(h: Partial<typeof authHooks>) {
  Object.assign(authHooks, h);
}

/**
 * A queued 401 from a retired workspace read must not recheck the replacement
 * view's caller. Consent checks outside the workspace may still need a refusal
 * after cancellation, so keep this policy local to these reads.
 */
export function workspaceRead(signal?: AbortSignal) {
  const tenure = authHooks.tenure?.();
  return {
    signal,
    onUnauthorized: () => {
      if (!signal?.aborted && !tenure?.aborted) return authHooks.unauthorized();
    },
  };
}

/**
 * The CSRF token for a request with this method, if it needs one. An unsafe request made
 * before the caller is known (a page that writes or queries by POST as soon as it opens)
 * waits for it instead of going out without the header.
 */
async function csrfFor(method: string | undefined): Promise<string | undefined> {
  if (!needsCsrf(method)) return undefined;
  if (authHooks.csrf() === undefined) await authHooks.ready();
  return authHooks.csrf();
}

/** `init` with the CSRF header added to unsafe requests of a session. */
async function withCsrf(init: RequestInit): Promise<RequestInit> {
  const token = await csrfFor(init.method);
  if (!token) return init;
  const headers = new Headers(init.headers);
  headers.set(CSRF_HEADER, token);
  return { ...init, headers };
}

type ApiRequestInit = RequestInit & {
  /** Automatic source to defer if this request starts or joins a caller check. */
  retry?: PollRetry;
  /** Override the app-wide 401 hook when a caller owns the lifetime of its request. */
  onUnauthorized?: () => void;
  /**
   * Runs right before the request is sent, after the wait for a CSRF token. What it throws
   * stops the request and reaches the caller unchanged, so it proves that nothing was sent.
   */
  beforeSend?: () => void;
};

/**
 * Fetch a path of the API. A dataset written as `name@branch` (see `onBranch`) works on
 * that branch: `branchPath` turns it into the path form or the `branch=` parameter.
 */
export async function request(
  path: string,
  { onUnauthorized, beforeSend, retry, ...init }: ApiRequestInit = {},
  maxResponseBytes?: number,
): Promise<Response> {
  const withToken = await withCsrf(init);
  beforeSend?.();
  let res: Response;
  try {
    res = await fetch(deploymentPath(branchPath(path, withToken.method)), withToken);
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'Cannot reach the Sparkles server', {
      detail: String(e),
    });
  }
  if (res.status === 401) {
    const check = (onUnauthorized ?? authHooks.unauthorized)();
    if (check) retry?.deferUntil(check);
  }
  if (!res.ok) {
    const error = await toError(res, maxResponseBytes);
    error.headers = res.headers;
    throw error;
  }
  return res;
}

/** Bound decoded response bytes before text/JSON materialization, even without Content-Length. */
export async function boundedText(res: Response, maxBytes: number): Promise<string> {
  if (!Number.isSafeInteger(maxBytes) || maxBytes < 1)
    throw new Error('Invalid response byte limit.');
  if (!res.body) throw new Error('The server returned no response body.');
  const reader = res.body.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  try {
    const declared = Number(res.headers.get('Content-Length'));
    if (declared > maxBytes)
      throw new Error(`The response exceeds the ${maxBytes} byte editor limit.`);
    for (;;) {
      const next = await reader.read();
      if (next.done) break;
      size += next.value.byteLength;
      if (size > maxBytes)
        throw new Error(`The response exceeds the ${maxBytes} byte editor limit.`);
      chunks.push(next.value);
    }
    const bytes = new Uint8Array(size);
    let at = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, at);
      at += chunk.length;
    }
    return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

export async function json<T>(path: string, init: ApiRequestInit = {}): Promise<T> {
  const res = await request(path, {
    ...init,
    headers: { Accept: 'application/json', ...(init.headers ?? {}) },
  });
  const text = await res.text();
  if (!text) return undefined as T;
  try {
    return JSON.parse(text) as T;
  } catch {
    throw new ApiError(res.status, 'Server returned invalid JSON', {
      detail: text.slice(0, 300),
    });
  }
}

const jsonBody = (body: unknown): RequestInit => ({
  method: 'POST',
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
});

// --- server ------------------------------------------------------------------

export async function ping(signal?: AbortSignal, retry?: PollRetry): Promise<string> {
  const res = await request('/api/v1/server/live', { signal, retry, cache: 'no-store' });
  return res.text();
}

export const serverInfo = (retry?: PollRetry) => json<ServerInfo>('/api/v1/server', { retry });

let serverInfoCache: { at: number; info: Promise<ServerInfo> } | null = null;

/**
 * `GET /api/v1/server` for callers that need only its settled parts (read-only mode, the map
 * style): one request serves every caller for `maxAgeMs`.
 */
export function cachedServerInfo(maxAgeMs = 60_000): Promise<ServerInfo> {
  if (!serverInfoCache || Date.now() - serverInfoCache.at > maxAgeMs) {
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

// --- formatting ---------------------------------------------------------------

/** The languages `POST /api/v1/tools/format` knows. */
export type FormatLanguage =
  | 'sparql'
  | 'turtle'
  | 'trig'
  | 'ntriples'
  | 'nquads'
  | 'jsonld'
  | 'shaclc';

/** The style options (the `.sparklesfmt.toml` keys in camelCase); omitted ones take the defaults. */
export type FormatOptions = {
  lineWidth?: number;
  indentWidth?: number;
  sort?: boolean;
  prunePrefixes?: boolean;
  directiveStyle?: 'sparql' | 'turtle';
  prefixGroups?: string[][];
  typeShorthand?: boolean;
  compactIris?: boolean;
  quoteStyle?: 'double' | 'preserve';
  operatorPosition?: 'leading' | 'trailing';
  turtleLayout?: 'diff' | 'conventional';
  alignValues?: boolean;
};

export type FormatRequest = {
  text: string;
  /** sniffed from the text when absent */
  language?: FormatLanguage;
  /** the cursor, in UTF-16 code units (the editor's unit) */
  cursorOffset?: number;
  options?: FormatOptions;
};

export type FormatWarning = {
  code: string;
  message: string;
  line: number;
  column: number;
};

export type FormatResult = {
  text: string;
  changed: boolean;
  language: FormatLanguage;
  /** the cursor mapped into `text` (UTF-16 code units), `null` without one */
  cursorOffset: number | null;
  warnings: FormatWarning[];
};

/**
 * Format a document. Throws an `ApiError`: `400` with `code` `syntax` and the error's `line`
 * and `column`, `400` `bad-request`, `415` for a language that does not format, `422` when the
 * formatter refuses its own output (`unsafe-format`, `unstable-format`, `unsupported-syntax`).
 */
export const format = (req: FormatRequest, signal?: AbortSignal) =>
  json<FormatResult>('/api/v1/tools/format', { ...jsonBody(req), ...workspaceRead(signal) });

export type LintSeverity = 'error' | 'warning' | 'info' | 'hint';

/** `POST /api/v1/tools/lint` (and the browser module's `lint`): SPARQL, Turtle or TriG. */
export type LintRequest = {
  text: string;
  language?: FormatLanguage;
  /** rule levels over the defaults: a severity or `off` */
  rules?: Record<string, LintSeverity | 'off'>;
  /** apply the safe fixes and return the fixed `text` */
  fix?: boolean;
};

export type LintEdit = { from: number; to: number; insert: string };

export type LintDiagnostic = {
  rule: string;
  severity: LintSeverity;
  message: string;
  line: number;
  column: number;
  endLine: number;
  endColumn: number;
  /** the range in UTF-16 code units (the editor's unit) */
  from: number;
  to: number;
  /** a safe fix */
  fix?: { title: string; edits: LintEdit[] };
};

export type LintResult = {
  language: string;
  diagnostics: LintDiagnostic[];
  /** with `fix`: the fixed text and the number of fixes applied */
  text?: string;
  applied?: number;
};

/**
 * Lint a document. A syntax error is a finding (`rule: 'syntax'`), not an error. Throws an
 * `ApiError`: `400` `bad-request`, `415` for a language lint does not take, `404` when the
 * server turned formatting off.
 */
export const lint = (req: LintRequest, signal?: AbortSignal) =>
  json<LintResult>('/api/v1/tools/lint', { ...jsonBody(req), ...workspaceRead(signal) });

// --- datasets -----------------------------------------------------------------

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

/** Remove the dataset's own compaction settings (`DELETE /api/v1/datasets/{ds}/settings/compaction`). */
export const clearCompaction = (ds: string) =>
  json<CompactionStatus>(`/api/v1/datasets/${enc(ds)}/settings/compaction`, { method: 'DELETE' });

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

export async function listTasks(retry?: PollRetry): Promise<Task[]> {
  const body = await json<Task[] | { tasks: Task[] }>('/api/v1/server/tasks', { retry });
  return Array.isArray(body) ? body : (body?.tasks ?? []);
}

export const getTask = (id: string, signal?: AbortSignal) =>
  json<Task>(`/api/v1/server/tasks/${enc(id)}`, { signal });

/** `POST /api/v1/server/tasks/{id}/cancel`: stop a cancellable task. */
export const cancelTask = (id: string) =>
  json<unknown>(`/api/v1/server/tasks/${enc(id)}/cancel`, { method: 'POST' });

export async function prefixes(ds: string): Promise<Record<string, string>> {
  const body = await json<{ prefixes: Record<string, string> }>(
    `/api/v1/datasets/${enc(ds)}/settings/prefixes`,
  );
  return body?.prefixes ?? {};
}

// --- schema discovery ---------------------------------------------------------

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

// --- SPARQL -------------------------------------------------------------------

export type QueryOptions = {
  onQueryId?: (id: string) => void;
  /** The id the read asks the server to use, before it is sent. It needs `onQueryId`. */
  onRequestId?: (id: string) => void;
  /** Ask the server to report the operators while the query runs (`lib/progress.ts`). */
  progress?: boolean;
  preview?: Preview;
  /** Repeated SPARQL protocol dataset selectors, in request order. */
  defaultGraphUris?: readonly string[];
  namedGraphUris?: readonly string[];
  /** Browser-side decoded response bound, enforced before JSON parsing. */
  maxResponseBytes?: number;
  send?: number;
  /**
   * How the server runs the query. `query` and `runStoredQuery` ask for `eager` unless
   * this names a mode, because most callers need an exact total. `server` sends no mode,
   * so the server's default applies, which is `auto`. The query page's table asks for
   * that and shows an unknown total when the server streamed the answer and stopped after
   * `send` rows. Its comparisons ask for `eager`, since they compare whole results.
   */
  execution?: 'auto' | 'streaming' | 'server';
  timeout?: number;
  /**
   * `reasoning=`: `false` reads the asserted data, `true` or `materialized` the
   * materialized inferences, and `demand` or `auto` derive at query time (spec F17).
   * Absent, the dataset's query-time default applies.
   */
  reasoning?: Reasoning;
  /** `reasoningProfile=` of a `demand` or `auto` query; absent, the dataset's profile. */
  reasoningProfile?: QueryTimeProfile;
  /** Ask what the answer was read from, which comes back as `meta.readReceipt`. */
  receipt?: boolean;
  /** Bypass the server's result cache. */
  nocache?: boolean;
  /**
   * `aggregate-errors=`: how MIN, MAX, AVG and GROUP_CONCAT treat errors. The UI's own
   * queries that want the least or greatest value present ask for `sparkles`.
   */
  aggregateErrors?: 'jena' | 'sparkles' | 'spec';
  /** Read a past state: `head`, `42`, `commit:42`, `time:<RFC 3339>`, `snapshot:NAME`. */
  at?: string;
  signal?: AbortSignal;
  /** Runs right before each request of the read is sent, as in `request`. */
  beforeSend?: () => void;
};

function queryParams(opts: QueryOptions): string {
  const p = new URLSearchParams();
  for (const iri of opts.defaultGraphUris ?? []) p.append('default-graph-uri', iri);
  for (const iri of opts.namedGraphUris ?? []) p.append('named-graph-uri', iri);
  if (opts.at) p.set('at', opts.at);
  if (opts.nocache) p.set('nocache', 'true');
  if (opts.receipt) p.set('receipt', 'true');
  if (opts.aggregateErrors) p.set('aggregate-errors', opts.aggregateErrors);
  if (opts.send != null) p.set('send', String(opts.send));
  if (opts.execution && opts.execution !== 'server') p.set('execution', opts.execution);
  if (opts.timeout != null) p.set('timeout', String(opts.timeout));
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  if (opts.reasoningProfile && (opts.reasoning === 'demand' || opts.reasoning === 'auto'))
    p.set('reasoningProfile', opts.reasoningProfile);
  const s = p.toString();
  return s ? `?${s}` : '';
}

/** The modes of query-time reasoning that `reasoning=` names besides `true` and `false`. */
export type ReasoningMode = 'materialized' | 'demand' | 'auto';
/** A `reasoning=` value. */
export type Reasoning = boolean | ReasoningMode;
/** The profiles a `demand` or `auto` query can name with `reasoningProfile=`. */
export type QueryTimeProfile = 'rdfs' | 'rdfs-simple' | 'owl-rl' | 'owl-ql';

/** What query-time reasoning derived, from the `Sparkles-Reasoning` header (spec F17 §2.3). */
export type Derivation = {
  mode: 'demand' | 'auto';
  derived: number;
  tables: number;
  cached: number;
};

/** Reads `Sparkles-Reasoning: demand; derived=48211; tables=3; cached=2`. */
export function parseReasoningHeader(v: string | null): Derivation | undefined {
  if (!v) return undefined;
  const [mode, ...params] = v.split(';').map((p) => p.trim());
  if (mode !== 'demand' && mode !== 'auto') return undefined;
  const num = (k: string) => {
    const p = params.find((x) => x.startsWith(`${k}=`));
    const n = p ? Number(p.slice(k.length + 1)) : NaN;
    return Number.isFinite(n) ? n : 0;
  };
  return { mode, derived: num('derived'), tables: num('tables'), cached: num('cached') };
}

/** Run a query and get the rich UI result format (rows + timing + plan). */
export async function query(
  ds: string,
  sparql: string,
  opts: QueryOptions = {},
): Promise<SparklesResult> {
  return (await queryWithReplay(ds, sparql, opts)).result;
}

export type QueryReplay = {
  commit: string;
  download: (
    accept: string,
    signal?: AbortSignal,
    progress?: (bytes: number) => void,
  ) => Promise<Blob>;
  compareOff: (preview: Preview, signal: AbortSignal) => Promise<SparklesResult>;
};

/** The server expands numeric selectors and renders instants in UTC to milliseconds. */
function canonicalSelector(selector: string): string {
  if (selector.startsWith('time:')) {
    const ms = Date.parse(selector.slice(5));
    if (Number.isFinite(ms)) return 'time:' + new Date(ms).toISOString();
  }
  return selector.replace(/^(?:commit:)?0*(\d+)$/, 'commit:$1');
}

/** Keep the actual POST body private to the run, outside the result, history and URLs. */
export async function queryWithReplay(
  ds: string,
  input:
    | string
    | {
        name: string;
        version?: number;
        digest?: string;
        /** Whose private query to run. Only an admin names another owner. */
        owner?: string;
        values: Record<string, string>;
      },
  opts: QueryOptions = {},
): Promise<{ result: SparklesResult; replay?: QueryReplay; identityConflict?: boolean }> {
  const stored = typeof input !== 'string';
  const path = stored
    ? `/api/v1/datasets/${enc(ds)}/stored-queries/${enc(input.name)}/run`
    : `/${enc(ds)}/sparql`;
  const contentType = stored ? 'application/x-www-form-urlencoded' : 'application/sparql-query';
  const payload = stored ? new URLSearchParams(input.values).toString() : input;
  // A saved read must stay read-only even on older servers. Writes reject
  // every explicit at selector, including head. Keep parameter values in POST.
  const requestedAt = opts.at || (stored ? 'head' : undefined);
  const params = queryParams({
    ...opts,
    at: requestedAt,
  });
  const expected = stored ? input.digest : undefined;
  const requestedVersion = stored ? input.version : undefined;
  const requestedSelector = requestedAt && canonicalSelector(requestedAt);
  const newRequestId = () =>
    opts.onQueryId && typeof globalThis.crypto?.randomUUID === 'function'
      ? crypto.randomUUID()
      : undefined;
  const post = (
    suffix: string,
    accept: string,
    signal?: AbortSignal,
    maxBytes?: number,
    definition = expected,
    requestId: string | undefined = newRequestId(),
    progress = false,
  ) =>
    request(
      path + suffix,
      {
        method: 'POST',
        headers: {
          'Content-Type': contentType,
          Accept: accept,
          ...(requestId ? { 'X-Request-Id': requestId } : {}),
          ...(progress ? { 'Sparkles-Progress': 'true' } : {}),
          ...(definition ? { 'Sparkles-Query-Digest': definition } : {}),
          ...(stored && input.owner ? { 'Sparkles-Query-Owner': input.owner } : {}),
        },
        body: payload,
        ...workspaceRead(signal),
        beforeSend: opts.beforeSend,
      },
      maxBytes,
    );
  const suffix =
    requestedVersion != null
      ? params + (params ? '&' : '?') + 'version=' + requestedVersion
      : params;
  const requestId = newRequestId();
  if (requestId) opts.onRequestId?.(requestId);
  const res = await post(
    suffix,
    SPARKLES_JSON,
    opts.signal,
    opts.maxResponseBytes ?? opts.preview?.bytes,
    expected,
    requestId,
    // without an id of the client's own, nobody can follow the query
    !!opts.progress && !!requestId,
  );
  const queryId = res.headers.get('Sparkles-Query-Id');
  if (queryId) opts.onQueryId?.(queryId);
  const body = (
    opts.preview
      ? await readPreview(res, {
          ...opts.preview,
          receiptRequested: opts.receipt,
          bytes: Math.min(opts.preview.bytes, opts.maxResponseBytes ?? Infinity),
        })
      : opts.maxResponseBytes == null
        ? await res.json()
        : JSON.parse(await boundedText(res, opts.maxResponseBytes))
  ) as SparklesResult;
  const inferences = parseInferencesHeader(res.headers.get('Sparkles-Inferences'));
  if (inferences) body.inferences = inferences;
  const derivation = parseReasoningHeader(res.headers.get('Sparkles-Reasoning'));
  if (derivation) body.derivation = derivation;
  const at = atInfo(res.headers);
  if (at) body.at = at;
  const result = normalizeResult(body);
  const scope = res.headers.get('Sparkles-Graph-Scope');
  if (scope) result.meta.graphScope ??= scope;
  if (res.headers.get('Sparkles-Describe-Truncated')?.toLowerCase() === 'true')
    result.meta.describeTruncated = true;
  const commit = res.headers.get('Sparkles-Commit');
  const dataset = res.headers.get('Sparkles-Dataset-Id');
  const branch = res.headers.get('Sparkles-Branch-Id');
  const selected = splitTarget(ds).branch;
  const branchName = res.headers.get('Sparkles-Branch');
  const version = res.headers.get('Sparkles-Query-Version');
  const digest = res.headers.get('Sparkles-Query-Digest');
  if (expected && digest !== expected)
    throw new Error('The saved query changed. Reopen it before running again.');
  if (requestedVersion != null && version != null && String(requestedVersion) !== version)
    throw new Error('The saved query version changed. Reopen it before running again.');
  // Missing replay headers are common on older servers. Only contradictory
  // evidence disqualifies the received rows from a comparison.
  const servingId = selected === MAIN ? dataset : branch;
  const servedCommit = commit == null ? result.meta.commit : Number(commit);
  const returnedSelector = at && canonicalSelector(at.selector);
  const selector = returnedSelector ?? requestedSelector;
  if (
    (commit != null && (!/^(0|[1-9]\d*)$/.test(commit) || !Number.isSafeInteger(servedCommit))) ||
    (requestedSelector && returnedSelector && requestedSelector !== returnedSelector) ||
    (selector?.startsWith('commit:') &&
      servedCommit != null &&
      selector !== `commit:${servedCommit}`) ||
    (result.meta.commit != null && result.meta.commit !== servedCommit) ||
    (scope != null && result.meta.graphScope !== scope) ||
    (selected === MAIN
      ? branch !== null || branchName !== null
      : (branchName != null && branchName !== selected) ||
        (branch != null && branch === dataset)) ||
    (servingId != null && result.meta.datasetId != null && result.meta.datasetId !== servingId)
  )
    return { result, identityConflict: true };
  if (
    res.status !== 200 ||
    !commit ||
    !dataset ||
    !scope ||
    (selected !== MAIN && (!branch || !branchName)) ||
    (stored && (!version || !/^\d+$/.test(version) || !digest))
  )
    return { result };

  const pinned = new URLSearchParams(params);
  pinned.delete('send');
  // the page shows the receipt of the run, not of its replays
  pinned.delete('receipt');
  pinned.set('at', `commit:${commit}`);
  if (stored && version) pinned.set('version', version);
  const replay = async (params: URLSearchParams, accept: string, signal?: AbortSignal) => {
    const response = await post(
      `?${params}`,
      accept,
      signal,
      RESULT_BYTES,
      stored ? (digest ?? undefined) : undefined,
    );
    const headers = response.headers;
    const replayAt = headers.get('Sparkles-At');
    if (
      response.status !== 200 ||
      (replayAt != null && canonicalSelector(replayAt) !== `commit:${commit}`) ||
      headers.get('Sparkles-Branch') !== branchName ||
      headers.get('Sparkles-Commit') !== commit ||
      headers.get('Sparkles-Dataset-Id') !== dataset ||
      headers.get('Sparkles-Branch-Id') !== branch ||
      headers.get('Sparkles-Graph-Scope') !== scope ||
      (stored &&
        (headers.get('Sparkles-Query-Version') !== version ||
          headers.get('Sparkles-Query-Digest') !== digest))
    ) {
      await response.body?.cancel().catch(() => {});
      throw new Error(
        'The server did not confirm the original dataset, branch, commit, graph scope and query version.',
      );
    }
    return response;
  };
  const graph = result.queryType === 'CONSTRUCT' || result.queryType === 'DESCRIBE';
  const download: QueryReplay['download'] = async (accept, signal, progress) => {
    if (graph && !downloadFormats(result).some((format) => format.accept === accept))
      throw new Error('Choose a dataset format to keep named graphs.');
    const response = await replay(pinned, accept, signal);
    if (graph && response.headers.get('Sparkles-Describe-Truncated')?.toLowerCase() === 'true') {
      await response.body?.cancel().catch(() => {});
      throw new Error('The server truncated the DESCRIBE result. No file was saved.');
    }
    const type = response.headers.get('Content-Type')?.split(';')[0].trim().toLowerCase();
    if (graph && type !== accept) {
      await response.body?.cancel().catch(() => {});
      throw new Error('The server did not return the requested graph format.');
    }
    return boundedDownload(response, undefined, progress);
  };
  const compareOff: QueryReplay['compareOff'] = async (preview, signal) => {
    const off = new URLSearchParams(pinned);
    off.set('send', String(preview.rows));
    off.set('reasoning', 'false');
    off.delete('reasoningProfile');
    const other = normalizeResult(
      await readPreview(await replay(off, SPARKLES_JSON, signal), preview),
    );
    if (other.meta.commit != null && other.meta.commit !== Number(commit))
      throw new Error('The comparison returned a different commit.');
    if (other.meta.datasetId != null && other.meta.datasetId !== (branch ?? dataset))
      throw new Error('The comparison returned a different dataset.');
    if (other.meta.graphScope != null && other.meta.graphScope !== scope)
      throw new Error('The comparison returned a different graph scope.');
    other.meta.commit = Number(commit);
    return other;
  };
  result.meta.commit ??= Number(commit);
  return { result, replay: { commit, download, compareOff } };
}

/** Run a query with an arbitrary Accept header and return the raw response body. */
export async function queryRaw(
  ds: string,
  sparql: string,
  accept: string,
  opts: QueryOptions = {},
): Promise<Blob> {
  const res = await request(`/${enc(ds)}/sparql${queryParams(opts)}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/sparql-query', Accept: accept },
    body: sparql,
    ...workspaceRead(opts.signal),
  });
  return res.blob();
}

/** Response of `/{ds}/update`: quad counts and server-side timing. */
export type UpdateResult = {
  inserted: number;
  deleted: number;
  operations: number;
  timing?: Timing;
  /** The commit the update produced (absent on servers that predate commits). */
  receipt?: Receipt;
};

/**
 * Run a SPARQL update. Asks for a commit receipt (`receipt=true`); servers that predate
 * receipts ignore the parameter.
 */
export function updateResponse(
  ds: string,
  sparql: string,
  signal?: AbortSignal,
): Promise<Response> {
  return request(`/${enc(ds)}/update?receipt=true`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/sparql-update',
      Accept: 'application/json',
    },
    body: sparql,
    signal,
  });
}

/** Run an update and read its counts and optional receipt. */
export async function update(
  ds: string,
  sparql: string,
  signal?: AbortSignal,
): Promise<UpdateResult | null> {
  const res = await updateResponse(ds, sparql, signal);
  // Fuseki answers with an HTML page; Sparkles with JSON counts.
  const text = await res.text();
  try {
    const body = JSON.parse(text);
    if (!body || typeof body.inserted !== 'number') return null;
    const receipt = receiptOf(body);
    return {
      inserted: body.inserted,
      deleted: body.deleted,
      operations: body.operations,
      timing: body.timing,
      ...(receipt ? { receipt } : {}),
    };
  } catch {
    return null;
  }
}

export function explain(
  ds: string,
  sparql: string,
  opts: { reasoning?: Reasoning; reasoningProfile?: QueryTimeProfile; signal?: AbortSignal } = {},
): Promise<ExplainResult> {
  const params = queryParams({
    reasoning: opts.reasoning,
    reasoningProfile: opts.reasoningProfile,
  });
  return json<ExplainResult>(`/api/v1/datasets/${enc(ds)}/sparql/plan${params}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({ query: sparql }).toString(),
    ...workspaceRead(opts.signal),
  });
}

/** Convenience: SELECT returning rows as objects keyed by variable name. */
export async function select(
  ds: string,
  sparql: string,
  opts: QueryOptions = {},
): Promise<Record<string, Term | undefined>[]> {
  return bindings(await query(ds, sparql, opts));
}

/** The rows of a table by variable name. */
export function bindings(r: SparklesResult): Record<string, Term | undefined>[] {
  const vars = r.vars ?? [];
  return (r.rows ?? []).map((row) =>
    Object.fromEntries(vars.map((v, i) => [v, row[i] ?? undefined])),
  );
}

export function isCursorPlan(p: PlanNode | CursorPlan): p is CursorPlan {
  return typeof (p as CursorPlan).operator === 'object' && (p as CursorPlan).operator !== null;
}

/**
 * Why this client cannot read the plan, or null when it can. It reads plan format 1, which
 * writes the id of every node, and format 2, which leaves them out and has each id derived
 * from the shape of the plan. A plan in any other format is not shown, as a newer format
 * could change what the members mean.
 */
export function planFormatProblem(p: PlanNode | CursorPlan): string | null {
  const f = p.planFormat;
  if (f === undefined || f === 1 || f === 2) return null;
  return `This plan is in format ${JSON.stringify(f)}, which this version of the UI cannot show. Update the UI to read it.`;
}

/**
 * A plan as `PlanView` reads it: a streamed `CursorPlan` becomes a `PlanNode` tree that
 * keeps `complete`, `materializes` and the reason, and every node gets its id.
 */
export function planOf(p: PlanNode | CursorPlan, id = '0'): PlanNode {
  const problem = planFormatProblem(p);
  if (problem) throw new Error(problem);
  if (isCursorPlan(p)) {
    const op = p.operator;
    return {
      ...op,
      columns: op.columns ?? [],
      sortedOn: op.sortedOn ?? [],
      id: p.id ?? op.id ?? id,
      complete: op.complete === false ? false : p.complete,
      materializes: p.materializes,
      reason: p.reason ?? null,
      children: p.children.map((c, i) => planOf(c, `${id}.${i}`)),
    };
  }
  return {
    ...p,
    columns: p.columns ?? [],
    sortedOn: p.sortedOn ?? [],
    id: p.id ?? id,
    children: (p.children ?? []).map((c, i) => planOf(c, `${id}.${i}`)),
  };
}

/**
 * Whether a result's total is unknown: the server streamed it and stopped after
 * `sentRows` rows, so there may be more. A streamed result that the row limit did not
 * reach is complete and has its total.
 */
export const totalUnknown = (meta: Pick<SparklesResult['meta'], 'totalRows' | 'status'>) =>
  meta.totalRows == null || meta.status === 'stopped';

export { resultLength };

export function normalizeResult(r: SparklesResult): SparklesResult {
  // Be lenient about variable names with a leading '?' and missing meta.
  if (r.vars) r.vars = r.vars.map((v) => v.replace(/^[?$]/, ''));
  // a streamed result's plan is read like an eager one
  // (a plan in a format this client does not know stays as it is, for `PlanView` to refuse)
  const plan = r.meta?.plan as PlanNode | CursorPlan | undefined;
  if (r.meta && plan && !planFormatProblem(plan)) r.meta.plan = planOf(plan);
  const sent = resultLength(r);
  r.meta ??= {
    totalRows: sent,
    sentRows: sent,
    timing: { parseMs: 0, planMs: 0, execMs: 0, serializeMs: 0, totalMs: 0 },
    plan: undefined as unknown as PlanNode,
  };
  return r;
}

// --- SHACL --------------------------------------------------------------------

/** One `sh:ValidationResult` in the compact JSON report of `/{ds}/shacl`. */
export type ShaclResult = {
  focusNode: Term;
  resultPath: Term | { type: 'path'; value: string } | null;
  value: Term | null;
  sourceShape: Term;
  sourceConstraintComponent: Term;
  sourceConstraint?: Term;
  severity: Term;
  messages: string[];
};

export type ShaclReport = { conforms: boolean; results: ShaclResult[] };

export type ShaclOptions = {
  maxResponseBytes?: number;
  /** Local response expectation for a draft read from this exact source/revision. */
  source?: { id: string; commit: number };
  /** `default`, `union` or a graph IRI. */
  graph?: string;
  /** Include materialized inferences (server default: yes, when present). */
  reasoning?: boolean;
  /** The syntax of the shapes: Turtle (the default) or SHACLC. */
  syntax?: 'turtle' | 'shaclc';
  /** Validate only these sample focus nodes against the inline shapes. */
  targets?: Term[];
  /** Inline RDF draft constants refer to this target's stored blank labels at `at`. */
  storedBlankNodes?: boolean;
  at?: string;
  timeout?: number;
  signal?: AbortSignal;
};

async function shaclRequest(
  ds: string,
  shapes: string,
  accept: string,
  opts: ShaclOptions,
): Promise<Response> {
  const p = new URLSearchParams();
  if (opts.graph) p.set('graph', opts.graph);
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  if (opts.at) p.set('at', opts.at);
  if (opts.timeout != null) p.set('timeout', String(opts.timeout));
  if (opts.storedBlankNodes != null) p.set('storedBlankNodes', String(opts.storedBlankNodes));
  for (const t of opts.targets ?? []) {
    if (t.type !== 'uri' && t.type !== 'bnode')
      throw new Error('A sample focus must be an IRI or blank node.');
    p.append('target', t.type === 'uri' ? `<${t.value}>` : `_:${t.value}`);
  }
  const qs = p.toString();
  const res = await request(
    `/${enc(ds)}/shacl${qs ? `?${qs}` : ''}`,
    {
      method: 'POST',
      headers: {
        'Content-Type': opts.syntax === 'shaclc' ? 'text/shaclc' : 'text/turtle',
        Accept: accept,
      },
      body: shapes,
      signal: opts.signal,
    },
    opts.maxResponseBytes,
  );
  if (opts.source) {
    const actual = res.headers.get('Sparkles-Branch-Id') ?? res.headers.get('Sparkles-Dataset-Id');
    if (
      actual !== opts.source.id ||
      res.headers.get('Sparkles-Commit') !== String(opts.source.commit)
    ) {
      await res.body?.cancel().catch(() => {});
      throw new Error(
        'The sample report does not confirm the captured source UUID and commit. Refresh the source before checking this draft.',
      );
    }
  }
  return res;
}

/** Validate a data graph against a shapes graph (Turtle or SHACLC); compact JSON report. */
export async function shacl(
  ds: string,
  shapes: string,
  opts: ShaclOptions = {},
): Promise<ShaclReport> {
  const res = await shaclRequest(ds, shapes, 'application/json', opts);
  return (
    opts.maxResponseBytes == null
      ? await res.json()
      : JSON.parse(await boundedText(res, opts.maxResponseBytes))
  ) as ShaclReport;
}

/** The largest report of a past state the client reads. */
const GUARD_REPORT_BYTES = 8 * 1024 * 1024;

/**
 * `POST /{ds}/shacl?shapes=guard&at=commit:N`: the state after commit `seq` against the
 * shapes of the write-time guard as they are now. The answer must name that commit, so a
 * server or proxy that ignores `at` cannot pass the head off as a past state.
 */
export async function guardReportAt(
  ds: string,
  seq: number,
  signal?: AbortSignal,
): Promise<ShaclReport> {
  const p = new URLSearchParams({ shapes: 'guard', at: `commit:${seq}` });
  const res = await request(
    `/${enc(ds)}/shacl?${p}`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded', Accept: 'application/json' },
      body: '',
      signal,
      cache: 'no-store',
    },
    GUARD_REPORT_BYTES,
  );
  if (res.headers.get('Sparkles-Commit') !== String(seq)) {
    await res.body?.cancel().catch(() => {});
    throw new Error(`The server did not confirm that it validated commit ${seq}.`);
  }
  return JSON.parse(await boundedText(res, GUARD_REPORT_BYTES)) as ShaclReport;
}

/** Same validation, report in an RDF syntax (e.g. `text/turtle`) for download. */
export async function shaclRaw(
  ds: string,
  shapes: string,
  accept: string,
  opts: ShaclOptions = {},
): Promise<Blob> {
  const res = await shaclRequest(ds, shapes, accept, opts);
  return res.blob();
}

// --- ShEx ---------------------------------------------------------------------

/** Why a node does not conform to a shape (`appinfo.failures` of a ShEx result). */
export type ShexFailure =
  | {
      kind: 'nodeKind' | 'datatype' | 'facet' | 'valueSet';
      value: Term;
      constraint: string;
    }
  | {
      kind: 'cardinality';
      predicate: string;
      inverse: boolean;
      min: number;
      max: number | null;
      count: number;
    }
  | { kind: 'closed' | 'extra'; predicate: string; value: Term }
  | { kind: 'noMatch'; detail: string }
  | { kind: 'reference'; shape: string; value: Term }
  | { kind: 'not' | 'external'; shape: string }
  | { kind: 'semAct'; extension: string; message: string };

/** One association of the result map of `/{ds}/shex`. */
export type ShexResult = {
  node: Term;
  shape: Term | { type: 'start' };
  status: 'conformant' | 'nonconformant';
  /** The first failure, in one line. */
  reason?: string;
  appinfo?: { failures: ShexFailure[]; prints?: string[] };
};

export type ShexReport = {
  conforms: boolean;
  counts: { conformant: number; nonconformant: number };
  results: ShexResult[];
  warnings: string[];
  millis: number;
};

export type ShexOptions = {
  /** `default`, `union` or a graph IRI. */
  graph?: string;
  /** Include materialized inferences (server default: yes, when present). */
  reasoning?: boolean;
  /** Report only nonconformant associations (the counts still cover all). */
  onlyNonconformant?: boolean;
  /** Base IRI of the schema's (and the shape map's) relative IRIs. */
  base?: string;
  signal?: AbortSignal;
};

/** Report formats of `/{ds}/shex` besides the JSON report. */
export type ShexFormat = 'shapemap' | 'smap' | 'text';

function shexRequest(
  ds: string,
  schema: string,
  map: string,
  format: 'json' | ShexFormat,
  opts: ShexOptions,
): Promise<Response> {
  const p = new URLSearchParams();
  if (opts.graph) p.set('graph', opts.graph);
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  if (opts.onlyNonconformant) p.set('results', 'nonconformant');
  if (opts.base) p.set('base', opts.base);
  if (format !== 'json') p.set('format', format);
  const qs = p.toString();
  return request(`/api/v1/datasets/${enc(ds)}/validation/shex${qs ? `?${qs}` : ''}`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Accept: 'application/json, text/plain',
    },
    // the envelope: the schema is sniffed (ShExJ when it starts with `{`, else ShExC)
    body: JSON.stringify({ schema, map }),
    signal: opts.signal,
  });
}

/** Validate a data graph against a ShEx schema (ShExC or ShExJ) and a compact shape map. */
export async function shex(
  ds: string,
  schema: string,
  map: string,
  opts: ShexOptions = {},
): Promise<ShexReport> {
  const res = await shexRequest(ds, schema, map, 'json', opts);
  return (await res.json()) as ShexReport;
}

/** Same validation, the result map in another format (e.g. `shapemap` JSON) for download. */
export async function shexRaw(
  ds: string,
  schema: string,
  map: string,
  format: ShexFormat,
  opts: ShexOptions = {},
): Promise<Blob> {
  const res = await shexRequest(ds, schema, map, format, opts);
  return res.blob();
}

// --- upload -------------------------------------------------------------------

export type UploadProgress = { loaded: number; total: number };

/** Body of a successful upload. */
export type UploadResult = {
  count?: number;
  tripleCount?: number;
  quadCount?: number;
  /** The CSV and TSV tables mapped to triples, one report each. */
  tables?: {
    file: string;
    rows: number;
    triples: number;
    warnings?: string[];
  }[];
  /** An RDF Patch that ended in `TA`, so it changed nothing. */
  aborted?: boolean;
  /** The commit the upload produced (absent on servers that predate commits). */
  receipt?: Receipt;
};

/** The multipart body of an upload. */
export function uploadForm(files: File[], graph?: string, mapping?: File | null): FormData {
  const form = new FormData();
  if (graph) form.append('graph', graph);
  if (mapping) form.append(mappingPart(mapping.name), mapping, mapping.name);
  for (const f of files) form.append('file', f, f.name);
  return form;
}

/** An RDF Patch file under its media type, which the browser does not know. */
export const patchBody = (file: File, type: string) =>
  new File([file], file.name, { type, lastModified: file.lastModified });

/** The condition that a patch applies to one head of one branch. */
export const patchExpect = (branchId: string, head: number) =>
  `expect=${enc(`urn:uuid:${branchId}#commit:${head}`)}`;

/**
 * A write on the condition that the branch is still at the reviewed head, whose receipt
 * must name that branch and the commit after it. XHR follows 307/308 before the caller can
 * inspect the response, while fetch can refuse the redirect before resending the body.
 */
async function reviewedWrite(
  ds: string,
  revision: UploadRevision,
  url: string,
  {
    requestId,
    ...init
  }: { method: 'POST' | 'PUT'; body: FormData | File; signal?: AbortSignal; requestId?: string },
): Promise<UploadResult> {
  if (!revision.supported) throw new Error('Conditional uploads are unavailable.');
  const csrf = await csrfFor(init.method);
  init.signal?.throwIfAborted();
  // a File body sends its own type as Content-Type, and a form its boundary
  const headers = new Headers({
    Accept: 'application/json',
    'If-Match': `W/"${revision.branchId}:${revision.head}:ttl"`,
  });
  if (csrf) headers.set(CSRF_HEADER, csrf);
  if (requestId) headers.set('X-Request-Id', requestId);
  const res = await fetch(deploymentPath(url), { ...init, headers, redirect: 'error' });
  // The caller handles a 401 only while it still owns this request.
  if (!res.ok) throw await toError(res);
  const body = await res.json().catch(() => null);
  if (!confirmedUpload(ds, revision, res.status, body, (key) => res.headers.get(key)))
    throw new ApiError(0, 'The upload receipt could not be verified.');
  return { ...body, receipt: receiptOf(body) };
}

/**
 * Replace every graph of a branch with one RDF file (`PUT /{ds}/data` without a graph), in
 * one commit and only while the branch is at the reviewed head.
 */
export const replaceDataset = (
  ds: string,
  file: File,
  revision: UploadRevision,
  signal?: AbortSignal,
) =>
  reviewedWrite(ds, revision, branchPath(`/${enc(ds)}/data?receipt=true`), {
    method: 'PUT',
    body: file,
    signal,
  });

/** Apply one RDF Patch file only while the branch is at the reviewed head. */
export function uploadPatch(
  ds: string,
  file: File,
  revision: UploadRevision,
  signal?: AbortSignal,
): Promise<UploadResult> {
  const type = patchType(file.name);
  if (!type) throw new Error(`${file.name} is not an RDF Patch.`);
  const expect = patchExpect(revision.branchId, revision.head);
  return reviewedWrite(ds, revision, branchPath(`/${enc(ds)}/patch?receipt=true&${expect}`), {
    method: 'POST',
    body: patchBody(file, type),
    signal,
  });
}

/**
 * Reviewed uploads refuse redirects and report indeterminate progress. Other uploads
 * use XHR for byte progress. All request a receipt. `tables` maps the CSV and TSV
 * files: `base` and `key` go in the query string, and a mapping or template file in the
 * part the server reads it from.
 */
export async function upload(
  ds: string,
  files: File[],
  opts: {
    graph?: string;
    tables?: { base?: string; key?: string; mapping?: File | null };
    revision?: UploadDestination;
    onProgress?: (p: UploadProgress) => void;
    /** The browser has finished sending the body. The server may still be processing it. */
    onUploadComplete?: () => void;
    /** Names the request, so that `followLoad` finds the task of its load. */
    requestId?: string;
    signal?: AbortSignal;
    /** check and count without writing (`?dryRun=true`) */
    dryRun?: boolean;
  } = {},
): Promise<UploadResult | string> {
  const csrf = await csrfFor('POST');
  opts.signal?.throwIfAborted();
  const form = uploadForm(files, opts.graph, opts.tables?.mapping);
  let params = opts.tables ? tableParams(opts.tables) : '';
  if (opts.dryRun) params = params ? `${params}&dryRun=true` : 'dryRun=true';
  const url = branchPath(`/${enc(ds)}/upload?receipt=true${params ? `&${params}` : ''}`);
  const revision = opts.revision;
  if (revision && revision !== 'unreviewed')
    return reviewedWrite(ds, revision, url, {
      method: 'POST',
      body: form,
      signal: opts.signal,
      requestId: opts.requestId,
    });
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open('POST', deploymentPath(url));
    xhr.setRequestHeader('Accept', 'application/json');
    if (csrf) xhr.setRequestHeader(CSRF_HEADER, csrf);
    if (opts.requestId) xhr.setRequestHeader('X-Request-Id', opts.requestId);
    xhr.upload.onprogress = (e) =>
      opts.onProgress?.({
        loaded: e.loaded,
        total: e.lengthComputable ? e.total : 0,
      });
    xhr.upload.onload = () => opts.onUploadComplete?.();
    xhr.onerror = () => reject(new ApiError(0, 'Upload failed: network error'));
    xhr.onabort = () => reject(new DOMException('Upload cancelled', 'AbortError'));
    xhr.onload = () => {
      let body: unknown = xhr.responseText;
      try {
        body = JSON.parse(xhr.responseText);
      } catch {
        /* text body */
      }
      if (xhr.status >= 200 && xhr.status < 300) {
        if (
          revision &&
          !confirmedUpload(ds, revision, xhr.status, body, (key) => xhr.getResponseHeader(key))
        )
          return reject(new ApiError(0, 'The upload receipt could not be verified.'));
        if (!body || typeof body !== 'object') return resolve(String(body ?? ''));
        const receipt = receiptOf(body as Record<string, unknown>);
        return resolve({ ...(body as UploadResult), receipt });
      }
      const b = body as {
        code?: string;
        error?: string;
        detail?: string;
        line?: number;
        column?: number;
      };
      reject(
        new ApiError(xhr.status, b?.error ?? `Upload failed (${xhr.status})`, {
          detail: b?.detail,
          line: b?.line,
          column: b?.column,
          code: b?.code,
          body: body && typeof body === 'object' ? (body as Record<string, unknown>) : undefined,
          requestId: xhr.getResponseHeader('X-Request-Id') ?? undefined,
        }),
      );
    };
    opts.signal?.addEventListener('abort', () => xhr.abort(), { once: true });
    xhr.send(form);
  });
}

export function errorMessage(e: unknown): string {
  if (e instanceof ApiError)
    return e.detail && e.detail !== e.message ? `${e.message}: ${e.detail}` : e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}

// --- reasoning status and diagnostics -------------------------------------------

/** `GET /api/v1/datasets/{ds}/reasoning`: a SHACL-AF rule group's execution rounds. */
export type ReasoningRuleGroupInfo = {
  shapeOrder: number;
  order: number;
  rules: number;
  rounds: number;
};

/** `GET /api/v1/datasets/{ds}/reasoning`: incremental reasoning delta breakdown. */
export type ReasoningRunChanges = {
  explicitAdded: number;
  explicitRemoved: number;
  checked: number;
  removed: number;
  derived: number;
  source: string;
};

/** `GET /api/v1/datasets/{ds}/reasoning`: telemetry from the last materialization run. */
export type ReasoningRunInfo = {
  method: string;
  fallback?: string;
  inferredAdded: number;
  inferredRemoved: number;
  changes?: ReasoningRunChanges;
  peakBytes?: number;
  baseScans?: number;
  threads?: number;
  maxRounds?: number;
  ruleGroups?: ReasoningRuleGroupInfo[];
};

/** `GET /api/v1/datasets/{ds}/settings/reason-query`: OWL 2 QL profile compatibility summary. */
export type OwlQlStatus = {
  axioms?: number;
  outsideCount?: number;
  outside?: { type?: string; ofn?: string; rule?: string; message?: string }[];
  checkedAt?: number;
  untyped?: number;
  error?: string;
};

/** `GET /api/v1/datasets/{ds}/settings/reason-query`: the dataset's query-time reasoning configuration and cache stats. */
export type QueryReasoningConfig = {
  default?: ReasoningMode | 'false' | 'off' | boolean;
  profile?: string;
  requestedProfile?: string;
  rules?: string;
  /** The input graphs of a derivation on demand, in place of the recorded ones. */
  inputs?: Partial<ReasonInputs>;
  maxDerived?: number;
  maxRewriteBranches?: number;
  stale?: string;
  owlQl?: OwlQlStatus;
  tables?: Record<string, unknown>;
};

/** `GET /api/v1/datasets/{ds}/reasoning`: the recorded reasoning and whether it is up to date. */
export type ReasoningStatus = {
  profile: string;
  inferred: number;
  at: string;
  /** Commit the inferences were materialized at (null: unknown, e.g. older status). */
  commit: number | null;
  head: number;
  /** null: freshness unknown. */
  stale: boolean | null;
  commitsSince: number | null;
  staleReason?: string;
  auto: {
    enabled: boolean;
    /** `server`: --auto-reason; `dataset`: the dataset's own setting */
    source?: 'server' | 'dataset';
    debounceSeconds?: number;
    maxDelaySeconds?: number;
    scheduledAt?: string;
  };
  warnings: string[];
  run?: ReasoningRunInfo;
  vocabularies?: string[];
  geoDefaultGeometry?: boolean;
  inputs?: ReasonInputs;
  inputGraphs?: string[];
  watchedGraphs?: string[];
  imports?: unknown[];
  fetchedImports?: string[];
};

/** Parsed `Sparkles-Inferences` response header (sent only when not fresh). */
export type InferencesNotice = {
  stale: boolean | null;
  commitsSince: number | null;
};

export function parseInferencesHeader(v: string | null): InferencesNotice | undefined {
  if (!v) return undefined;
  const [state, ...params] = v.split(';').map((p) => p.trim());
  const since = params.find((p) => p.startsWith('commits-since='));
  const n = since ? Number(since.slice('commits-since='.length)) : NaN;
  return {
    stale: state === 'stale' ? true : null,
    commitsSince: Number.isFinite(n) ? n : null,
  };
}

export async function reasonStatus(ds: string, retry?: PollRetry): Promise<ReasoningStatus | null> {
  const body = await json<ReasoningStatus | { reasoning: null; head: number }>(
    `/api/v1/datasets/${enc(ds)}/reasoning`,
    { retry },
  );
  return body && 'profile' in body ? body : null;
}

/** The dataset's own automatic re-run setting (`PUT /api/v1/datasets/{ds}/settings/reason-auto`). */
export const setAutoReasoning = (ds: string, enabled: boolean) =>
  json<ReasoningStatus>(`/api/v1/datasets/${enc(ds)}/settings/reason-auto`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ enabled }),
  });

/** Drop the dataset's own setting: the server's `--auto-reason` applies again. */
export const clearAutoReasoning = (ds: string) =>
  json<ReasoningStatus>(`/api/v1/datasets/${enc(ds)}/settings/reason-auto`, { method: 'DELETE' });

/** Re-run the recorded profile (including custom rules). */
export const rerunReasoning = (ds: string, refreshImports?: boolean) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/reasoning`, jsonBody({ rerun: true, refreshImports }));

/** `GET /api/v1/datasets/{ds}/settings/reason-query`: the dataset's query-time reasoning setting and OWL 2 QL check. */
export async function queryReasoningStatus(
  ds: string,
  signal?: AbortSignal,
): Promise<QueryReasoningConfig | null> {
  try {
    return await json<QueryReasoningConfig>(
      `/api/v1/datasets/${enc(ds)}/settings/reason-query`,
      workspaceRead(signal),
    );
  } catch (e) {
    if (e instanceof ApiError && (e.status === 404 || e.status === 501)) return null;
    throw e;
  }
}

export const DIAGNOSTIC_CHECKS = [
  'nothing-member',
  'disjoint-classes',
  'all-disjoint-classes',
  'complement-classes',
  'max-cardinality-zero',
  'max-qualified-cardinality-zero',
  'same-different',
  'all-different',
  'functional-literal-conflict',
  'irreflexive-property',
  'asymmetric-property',
  'disjoint-properties',
  'all-disjoint-properties',
  'negative-property-assertion',
  'thing-empty',
  'literal-not-in-datatype',
  'unsatisfiable-class',
] as const;
export type DiagnosticCheck = (typeof DIAGNOSTIC_CHECKS)[number];

export type DiagnosticsReport = {
  diagnosticsFormat: 1;
  dataset: string;
  commit: number;
  computedAt: string;
  scope: {
    graph: 'default';
    inferences: {
      included: boolean;
      profile?: string;
      stale?: boolean | null;
      commitsSince?: number | null;
    };
    closure: 'subclass' | 'none';
  };
  status: 'violations-found' | 'none-found' | 'incomplete';
  note: string;
  checks: {
    id: string;
    rules: string[];
    severity: 'inconsistency' | 'warning';
    status: 'violations' | 'none' | 'truncated' | 'timeout' | 'error';
    findings: number;
    millis: number;
    error?: string;
  }[];
  findings: {
    check: string;
    rule: string;
    severity: 'inconsistency' | 'warning';
    focus: Term;
    evidence: Record<string, Term | Term[]>;
    basis: 'asserted' | 'uses-inferences';
    message: string;
    justification?: Justification | null;
    justificationComplete?: boolean;
  }[];
  justificationsComplete?: boolean;
  justificationChecks?: number;
};

export type DiagnosticFinding = DiagnosticsReport['findings'][number];
export type SupportFact = {
  triple: [Term, Term, Term];
  graph: 'default' | Term;
  role: 'schema' | 'assertion';
};
export type Justification = { facts: SupportFact[] };
export type JustificationResult = {
  class: string | null;
  finding: DiagnosticFinding | null;
  holds: boolean;
  justifications: Justification[];
  complete: boolean;
};
export type JustificationReport = {
  justificationFormat: 1;
  commit: number;
  results: JustificationResult[];
  checks: number;
  complete: boolean;
};
export type EntailmentDiff = {
  entailmentDiffFormat: 1;
  from: { selector: string; commit: number };
  to: { selector: string; commit: number };
  added: number;
  removed: number;
  sample: { added: [Term, Term, Term][]; removed: [Term, Term, Term][] };
  byPredicate: Record<string, { added: number; removed: number }>;
  byClass: Record<string, { added: number; removed: number }>;
  newFindings: DiagnosticFinding[];
  sampleTruncated: boolean;
  findingsComplete: boolean;
  warnings: string[];
};
export function entailmentDiff(
  ds: string,
  from: string,
  to: string,
  opts: { profile?: string; signal?: AbortSignal } = {},
): Promise<EntailmentDiff> {
  const query = new URLSearchParams({ from, to });
  if (opts.profile) query.set('profile', opts.profile);
  return json<EntailmentDiff>(`/api/v1/datasets/${enc(ds)}/reasoning/diff?${query}`, {
    signal: opts.signal,
    cache: 'no-store',
  });
}
export type JustificationInputs = {
  dataGraphs: string[];
  ontologyGraphs?: string[];
  imports?: 'none' | 'dataset' | 'fetch';
};

export function justify(
  ds: string,
  target: { finding?: DiagnosticFinding; class?: string; classes?: 'all' },
  opts: {
    at?: string;
    profile?: string;
    inputs?: JustificationInputs;
    signal?: AbortSignal;
  } = {},
): Promise<JustificationReport> {
  return json<JustificationReport>(`/api/v1/datasets/${enc(ds)}/reasoning/justify`, {
    ...jsonBody({
      ...target,
      at: opts.at,
      profile: opts.profile === 'asserted' ? 'rules' : opts.profile,
      rules: opts.profile === 'asserted' ? '' : undefined,
      inputs: opts.inputs,
    }),
    signal: opts.signal,
  });
}

export type DiagnosticsOptions = {
  checks?: string[];
  limit?: number;
  reasoning?: boolean;
  closure?: 'subclass' | 'none';
  justify?: boolean;
  signal?: AbortSignal;
};

/** `GET /api/v1/datasets/{ds}/reasoning/diagnostics`: OWL 2 RL inconsistency checks. */
export function diagnostics(ds: string, opts: DiagnosticsOptions = {}): Promise<DiagnosticsReport> {
  const p = new URLSearchParams();
  if (opts.checks?.length) p.set('checks', opts.checks.join(','));
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  if (opts.closure) p.set('closure', opts.closure);
  if (opts.justify) p.set('justify', 'true');
  const qs = p.toString();
  return json<DiagnosticsReport>(
    `/api/v1/datasets/${enc(ds)}/reasoning/diagnostics${qs ? `?${qs}` : ''}`,
    {
      signal: opts.signal,
    },
  );
}

// --- clone ------------------------------------------------------------------------

export type DatasetOrigin = {
  originFormat: 1;
  clonedAt: string;
  source: {
    name: string;
    path?: string;
    version: number;
    generation: string;
    quads: number;
  };
  forkedFrom: { id: string; seq: number };
  inferences: 'copy' | 'drop';
  /** A partial clone's selection. */
  graphs?: string[];
  /** How the index was made; absent on servers that predate it. */
  method?: CloneMethod;
};

/** Copy one snapshot of `ds` into the new dataset `name` (a task); see `cloneBody`. */
export const cloneDataset = (ds: string, name: string, opts: CloneOptions = {}) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/clone`, jsonBody(cloneBody(name, opts)));

// --- commits ----------------------------------------------------------------------

export type CommitKind =
  | 'create'
  | 'baseline'
  | 'update'
  | 'gsp-put'
  | 'gsp-post'
  | 'gsp-delete'
  | 'upload'
  | 'load'
  | 'reason'
  | 'reason-clear'
  | 'transaction'
  | 'embed'
  | 'patch'
  | 'merge'
  | 'graphrag'
  | 'view'
  | 'unknown';

/** One commit: the state after a write that changed data. */
export type Commit = {
  seq: number;
  parent: number | null;
  /** `commit:42` */
  ref: string;
  /** RFC 3339 UTC with milliseconds, never decreasing along the sequence. */
  timestamp: string;
  kind: CommitKind;
  /**
   * Net change relative to the parent. The counts cover every graph, so the server
   * leaves them out for a caller whose grants cover only some graphs.
   */
  inserted?: number;
  deleted?: number;
  /** Dataset size after the commit, absent for a caller restricted to some graphs. */
  quads?: number;
  /** Index generation the commit was made in. */
  generation: string;
  /** Made by rebuilding the index. */
  bulk: boolean;
  /**
   * false: a bulk commit that also deleted, whose counts may include a quad twice.
   * Absent with the counts for a caller restricted to some graphs.
   */
  exact?: boolean;
  /** Rebuilt from a write-ahead log record without commit metadata. */
  reconstructed?: boolean;
  /** The write skipped the dataset's write-time validation (a bypass). */
  unvalidated?: boolean;
  /** A point-in-time read (`at`) can still see this commit; absent on older servers. */
  reconstructable?: boolean;
  /** Named snapshots that pin this commit. */
  snapshots?: string[];
  /** The message recorded with the commit. */
  message?: string;
  /** The branch that made the commit (null once deleted); absent on servers without branches. */
  branch?: string | null;
  branchId?: string;
  /** A merge commit's second parent: the merged commit. */
  mergedFrom?: { branch: string | null; branchId: string; seq: number };
};

/** What a write produced: the new commit, or the unchanged head when nothing changed. */
export type Receipt = {
  dataset: string;
  datasetId: string;
  committed: boolean;
  commit: Commit;
};

/** The receipt members of a write response body, if it has them. */
export function receiptOf(body: Record<string, unknown> | null | undefined): Receipt | undefined {
  if (!body || typeof body.committed !== 'boolean') return undefined;
  const c = body.commit as Commit | undefined;
  if (!c || typeof c !== 'object' || typeof c.seq !== 'number') return undefined;
  return {
    dataset: String(body.dataset ?? ''),
    datasetId: String(body.datasetId ?? ''),
    committed: body.committed,
    commit: c,
  };
}

/** `GET /api/v1/datasets/{ds}/commits`: a page of the commit catalog, newest first. */
export type CommitPage = {
  dataset: string;
  datasetId: string;
  head: number;
  /** Oldest commit whose metadata is still available. */
  firstRetained: number;
  /** false while the catalog lags the write-ahead log after a write error. */
  complete: boolean;
  /** Oldest commit a point-in-time read can see; absent on older servers. */
  oldestReconstructable?: number | null;
  reconstructable?: { from: number; to: number }[];
  commits: Commit[];
  /** URL of the next (older) page, or null. */
  next: string | null;
};

/** Newest commits first; `before` pages backwards from a sequence number. */
export function commits(
  ds: string,
  opts: { before?: number; limit?: number; signal?: AbortSignal } = {},
): Promise<CommitPage> {
  const p = new URLSearchParams();
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.before != null) p.set('before', String(opts.before));
  const qs = p.toString();
  return json<CommitPage>(`/api/v1/datasets/${enc(ds)}/commits${qs ? `?${qs}` : ''}`, {
    ...workspaceRead(opts.signal),
    cache: 'no-store',
  });
}

/** `GET /api/v1/datasets/{ds}/commits/{ref}`: one commit, by `42`, `commit:42` or `head`. */
export const commit = (ds: string, ref: string, signal?: AbortSignal) =>
  json<{ dataset: string; datasetId: string; commit: Commit }>(
    `/api/v1/datasets/${enc(ds)}/commits/${encodeURIComponent(ref)}`,
    { signal, cache: 'no-store' },
  ).then((r) => r.commit);

/** One run of consecutive commits of `GET /api/v1/datasets/{ds}/commits/timeline`. */
export type TimelineBucket = {
  firstSeq: number;
  lastSeq: number;
  firstTime: string;
  lastTime: string;
  commits: number;
  /** Quads added and removed by the commits; absent for a caller limited to some graphs. */
  inserted?: number;
  deleted?: number;
  /** The commits of each kind (`update`, `merge`, ...). */
  kinds: Record<string, number>;
  merges: number;
  snapshots: number;
};

export type CommitTimeline = {
  dataset: string;
  datasetId: string;
  head: number;
  firstSeq: number;
  lastSeq: number;
  /** The commits in range whose metadata is retained. */
  commits: number;
  /** The commit numbers each bucket spans. */
  bucketWidth: number;
  oldestReconstructable?: number | null;
  readable: { from: number; to: number }[];
  buckets: TimelineBucket[];
};

/** The commits of a branch in at most `buckets` runs, for a slider over a long history. */
export function commitTimeline(
  ds: string,
  opts: { buckets?: number; from?: number; to?: number; signal?: AbortSignal } = {},
): Promise<CommitTimeline> {
  const p = new URLSearchParams();
  if (opts.buckets != null) p.set('buckets', String(opts.buckets));
  if (opts.from != null) p.set('from', String(opts.from));
  if (opts.to != null) p.set('to', String(opts.to));
  const qs = p.toString();
  return json<CommitTimeline>(`/api/v1/datasets/${enc(ds)}/commits/timeline${qs ? `?${qs}` : ''}`, {
    signal: opts.signal,
    cache: 'no-store',
  });
}

// --- branches and merges (F09) -------------------------------------------------------

/** A branch of a dataset (`GET /api/v1/datasets/{ds}/branches`). */
export type Branch = {
  name: string;
  id: string;
  ordinal: number;
  /** The head commit and its time. */
  head: number;
  modified: string;
  /** The commit it started from; null for `main`. */
  from: { branch: string | null; branchId: string; seq: number } | null;
  /** The branch it was created from; null for `main`. */
  upstream: string | null;
  /** The merge base with its upstream. */
  mergeBase: { branch: string; seq: number } | null;
  /** Commits relative to its upstream. */
  ahead: number;
  behind: number;
  protected: boolean;
  note: string | null;
  created: string;
  /** `linked`: it reads its upstream's index files until its first compaction. */
  storage: { linked: boolean; ownBytes: number; heldBytes: number; generation?: string };
  broken?: boolean;
};

export type BranchList = {
  dataset: string;
  datasetId: string;
  branches: Branch[];
  uploadBranchIfMatch?: boolean;
};

/**
 * `GET /api/v1/datasets/{ds}/branches`: `main` first, then by name.
 */
export const branches = (
  ds: string,
  signal?: AbortSignal,
  retry?: PollRetry,
  beforeSend?: () => void,
  onUnauthorized?: () => void,
) =>
  json<BranchList>(`/api/v1/datasets/${enc(ds)}/branches`, {
    ...workspaceRead(signal),
    ...(onUnauthorized ? { onUnauthorized } : {}),
    retry,
    beforeSend,
    cache: 'no-store',
  });

/**
 * `POST /api/v1/datasets/{ds}/branches`: a branch of `from` (default `main`) at `at` (default the head;
 * `commit:N`, `snapshot:NAME` or `time:…`). Errors: `409` `branch-exists` or
 * `branch-limit`, `400` `invalid-branch`.
 */
export const createBranch = (
  ds: string,
  body: { name: string; from?: string; at?: string; protected?: boolean; note?: string },
  beforeSend?: () => void,
) => json<Branch>(`/api/v1/datasets/${enc(ds)}/branches`, { ...jsonBody(body), beforeSend });

/** `PATCH /api/v1/datasets/{ds}/branches/{name}`: rename, change protection or edit its note. */
export const updateBranch = (
  ds: string,
  name: string,
  body: { name?: string; protected?: boolean; note?: string | null },
  beforeSend?: () => void,
) =>
  json<Branch & { grantsChanged?: number }>(`/api/v1/datasets/${enc(ds)}/branches/${enc(name)}`, {
    ...jsonBody(body),
    method: 'PATCH',
    beforeSend,
  });

/**
 * `DELETE /api/v1/datasets/{ds}/branches/{name}`. Without `force`, a branch with unmerged commits answers
 * `409` `unmerged`, and a branch that others start from answers `409` `has-children`.
 */
export async function deleteBranch(
  ds: string,
  name: string,
  force = false,
  beforeSend?: () => void,
): Promise<void> {
  await request(`/api/v1/datasets/${enc(ds)}/branches/${enc(name)}${force ? '?force=true' : ''}`, {
    method: 'DELETE',
    beforeSend,
  });
}

/** A conflicting cell (or subject) of a merge: the objects on each side, in N-Triples. */
export type ConflictCell = {
  /** null: the default graph */
  graph: string | null;
  subject: string;
  predicate?: string;
  base: string[];
  /** the target's */
  ours: string[];
  /** the source's */
  theirs: string[];
};

/** A merge's preview, result or conflict report: the members they share. */
export type MergeOutcome = {
  merged?: boolean;
  upToDate?: boolean;
  fastForward?: boolean;
  source: { branch: string; branchId?: string; seq: number };
  target: { branch: string; branchId?: string; seq: number };
  base: { branch: string; seq: number } | null;
  changes?: { inserted: number; deleted: number };
  /** A preview's or a result's `{found, resolved}`; a conflict report's count. */
  conflicts?: { found: number; resolved: number } | number;
  /** The merge commit (`kind: "merge"`) of a merge that committed. */
  commit?: Commit | null;
  inferences?: { excluded: number; stale: boolean } | null;
  entailments?: EntailmentDiff | null;
  /** When conflicts remain: how many (in a preview), and the report. */
  conflictCount?: number;
  error?: string;
  code?: string;
  scope?: 'cell' | 'subject' | 'quad';
  truncated?: boolean;
  graphs?: { graph: string | null; conflicts: number }[];
  cells?: ConflictCell[];
  entailmentsUnavailable?: string;
  previewOutcome?: string;
  /** The verdict of the target's required gate suites, when the candidate was judged. */
  gate?: GateVerdict | null;
};

/** `POST /api/v1/datasets/{ds}/merge` with `dryRun: true`: what merging would do. It never writes. */
export async function mergePreview(
  ds: string,
  source: string,
  target: string,
  signal?: AbortSignal,
  /** the most conflicts listed (default 100, at most 10,000) */
  limit?: number,
  analysis: { entailments?: boolean; profile?: string } = {},
): Promise<MergeOutcome> {
  const body: MergeRequest = {
    source,
    target,
    dryRun: true,
    ...(limit != null ? { limit } : {}),
    ...(analysis.entailments ? { entailments: true } : {}),
    ...(analysis.profile ? { profile: analysis.profile } : {}),
  };
  const res = await json<MergeOutcome | MergeDryRun>(`/api/v1/datasets/${enc(ds)}/merge`, {
    ...jsonBody(body),
    signal,
    cache: 'no-store',
  });
  if ('dryRun' in res && res.dryRun && res.merge) {
    return {
      ...res.merge,
      ...('entailments' in res ? { entailments: res.entailments } : {}),
      ...(res.entailmentsUnavailable !== undefined
        ? { entailmentsUnavailable: res.entailmentsUnavailable }
        : {}),
      ...(res.outcome !== undefined && res.merge.previewOutcome === undefined
        ? { previewOutcome: res.outcome }
        : {}),
    };
  }
  return res as MergeOutcome;
}

/**
 * `POST /api/v1/datasets/{ds}/merge`. `expect` holds the heads the caller saw, and a head that moved
 * since answers `409` `head-moved`. Conflicts answer `409` `merge-conflict` with the
 * report as the error's `body`.
 */
export const merge = (ds: string, body: MergeRequest, beforeSend?: () => void) =>
  json<MergeOutcome>(`/api/v1/datasets/${enc(ds)}/merge`, { ...jsonBody(body), beforeSend });

/** A choice for conflicts: per graph, per subject or per cell (terms in N-Triples). */
export type Resolution = {
  /** null: the default graph */
  graph: string | null;
  subject?: string;
  predicate?: string;
  take: 'ours' | 'theirs' | 'base' | 'union' | 'objects';
  /** with `objects`: the cell's new objects */
  objects?: string[];
};

/** The body of `POST /api/v1/datasets/{ds}/merge`. */
export type MergeRequest = {
  gateOverride?: { checks: string[]; reason: string };
  source: string;
  target?: string;
  ff?: 'auto' | 'only';
  conflicts?: 'cell' | 'subject' | 'quad';
  onConflict?: 'fail' | 'ours' | 'theirs' | 'union';
  resolutions?: Resolution[];
  expect?: { source?: number; target?: number; sourceId?: string; targetId?: string };
  inferences?: 'exclude' | 'include';
  message?: string;
  limit?: number;
  dryRun?: boolean;
  entailments?: boolean;
  profile?: string;
  /** with `dryRun`: list this many of the merge commit's changes */
  changes?: number;
};

/** A write guard's report, as a refused write (`422`) or a dry run carries it. */
export type GuardReport = {
  language?: 'shacl' | 'shex';
  status?: string;
  blocking?: number;
  total?: number;
  truncated?: boolean;
  results?: Record<string, unknown>[];
  /** grandfather mode: the blocking results the write introduced */
  introduced?: number;
  shapesError?: string;
  /** a combined guard's sections, one per language */
  guards?: GuardReport[];
};

/** The answer of a merge's dry run: the write preview of the merge commit. */
export type MergeDryRun = {
  dryRun: true;
  wouldCommit: boolean;
  /** `commit`, `no-change`, `rejected`, `storage-refused` … */
  outcome: string;
  head: number;
  changes?: { total: number; limit: number; truncated: boolean; quads: DiffQuad[] };
  validation?: GuardReport;
  error?: string;
  merge?: MergeOutcome;
  entailments?: EntailmentDiff | null;
  entailmentsUnavailable?: string;
};
export type WritePreview = MergeDryRun;

/** `POST /api/v1/datasets/{ds}/merge` with `dryRun: true`. */
export const mergeDryRun = (ds: string, body: MergeRequest, signal?: AbortSignal) =>
  json<MergeDryRun>(`/api/v1/datasets/${enc(ds)}/merge`, {
    ...jsonBody({ ...body, dryRun: true }),
    signal,
  });

/** `GET /api/v1/datasets/{ds}/commit-graph`: the commits of several branches, newest first. */
export function commitGraph(
  ds: string,
  opts: { branches?: string[]; limit?: number; next?: string | null; signal?: AbortSignal } = {},
): Promise<CommitGraphPage> {
  const init = { signal: opts.signal, cache: 'no-store' as const };
  if (opts.next) return json<CommitGraphPage>(opts.next, init);
  const p = new URLSearchParams();
  if (opts.branches?.length) p.set('branches', opts.branches.join(','));
  if (opts.limit != null) p.set('limit', String(opts.limit));
  const qs = p.toString();
  return json<CommitGraphPage>(
    `/api/v1/datasets/${enc(ds)}/commit-graph${qs ? `?${qs}` : ''}`,
    init,
  );
}

// --- spatial index (GeoSPARQL) -----------------------------------------------------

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

// --- full-text search --------------------------------------------------------------

export type TextState = 'ready' | 'stale' | 'rebuilding' | 'failed';

export type TextConfig = {
  /** Default "all". */
  predicates?: 'all' | string[];
  graphs?: { include?: 'all' | string[]; exclude?: string[] };
  maxTextBytes?: number;
  maxHits?: number;
};

export type TextStatus = {
  enabled: true;
  state: TextState;
  docs: number;
  /** The commit the index reflects; ready when equal to `storeSeq`. */
  seq: number;
  storeSeq: number;
  epoch: number;
  diskBytes: number;
  segments: number;
  config: TextConfig;
  formatVersion: number;
  lastRebuild?: { at: string; ms: number; docs: number };
  /** What went wrong: `index-failed`. */
  code?: string;
  message?: string;
};

/**
 * `GET /api/v1/datasets/{ds}/indexes/text`: the index status, or null when full-text search is disabled for
 * the dataset. Throws an ApiError with status 501 on servers built without it.
 */
export async function textStatus(
  ds: string,
  signal?: AbortSignal,
  retry?: PollRetry,
): Promise<TextStatus | null> {
  const body = await json<TextStatus | { enabled: false }>(
    `/api/v1/datasets/${enc(ds)}/indexes/text`,
    {
      ...workspaceRead(signal),
      retry,
      cache: 'no-store',
    },
  );
  return body && body.enabled ? body : null;
}

/** Enable or reconfigure full-text search; the index is built by the returned task. */
export const enableText = (ds: string, config: TextConfig = {}) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/indexes/text`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(config),
  });

/** Disable full-text search and delete the index. */
export const disableText = (ds: string) =>
  json<unknown>(`/api/v1/datasets/${enc(ds)}/indexes/text`, { method: 'DELETE' });

/** Rebuild the index from the current data (`409` while a rebuild runs). */
export const rebuildText = (ds: string) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/indexes/text/rebuild`, { method: 'POST' });

// --- vector indexes ----------------------------------------------------------------

export type VectorMetric = 'cosine' | 'dot' | 'euclidean';
export type VectorIndexState = 'ready' | 'building' | 'failed' | 'over-budget';

/** The HNSW settings of an index (the defaults are 16, 128 and 128). */
export type HnswConfig = {
  m?: number;
  efConstruction?: number;
  efSearch?: number;
};

/** The body of `PUT /api/v1/datasets/{ds}/indexes/vector/{name}`. */
export type VectorIndexConfig = {
  predicate: string;
  dimension: number;
  /** Default cosine. */
  metric?: VectorMetric;
  /** A label of the embedding model, not interpreted. */
  model?: string;
  /** `false` keeps only the packed vectors, which are searched exactly. */
  hnsw?: HnswConfig | false;
  /** Searches over at most this many rows are exact; default 10000. */
  exactThreshold?: number;
  /** Compute the vectors with an OpenAI-compatible embeddings endpoint. */
  embedding?: EmbeddingConfig;
};

/** Where an embedding request's bearer token comes from (the API accepts `secret`). */
export type EmbeddingApiKey = { secret: string } | { env: string } | { file: string };

/** `VectorIndexConfig.embedding`: which literals are embedded, and by which endpoint. */
export type EmbeddingConfig = {
  /** The endpoint, unless `provider` names one of the model configuration. */
  url?: string;
  /** A provider of the model configuration (`local`, `openai` or `ollama` kind). */
  provider?: string;
  model: string;
  apiKey?: EmbeddingApiKey;
  sendDimensions?: boolean;
  predicates?: string[];
  languages?: string[];
  classes?: string[];
  query?: string;
  combine?: boolean;
  inputPrefix?: string;
  queryPrefix?: string;
  queryText?: boolean;
  batchSize?: number;
  maxInputChars?: number;
  chunking?: { size: number; overlap?: number; unit?: 'chars' | 'tokens' };
  requestsPerMinute?: number;
  tokensPerMinute?: number;
  maxRetries?: number;
  timeoutSecs?: number;
};

export type EmbeddingState = 'idle' | 'scanning' | 'embedding' | 'backoff' | 'paused' | 'disabled';

/** The embedding worker of an index that computes its vectors. */
export type EmbeddingStatus = {
  state: EmbeddingState;
  model: string;
  /** The endpoint's URL without credentials or query. */
  endpoint: string;
  /** Subjects (per graph) waiting to be embedded. */
  backlog: number;
  /** A full pass in progress. */
  scan?: { done: number; total: number };
  /** Every commit up to this one has its text embedded. */
  appliedSeq: number;
  headSeq: number;
  /** Since the store was opened. */
  embedded: number;
  requests: number;
  failed: number;
  lastError?: { at: string; code?: string; message: string; subject?: string };
  /** When the worker tries again, in backoff. */
  retryAt?: string;
  lastBatch?: { at: string; inputs: number; ms: number };
  /** The index's embedding configuration (it names secrets, never holds keys). */
  config: EmbeddingConfig;
  /** The local model that `config.provider` names, when it is of the local kind. */
  local?: LocalModelStatus;
};

/** A model of a `local` provider and its state in the server (spec F12). */
export type LocalModelStatus = {
  provider: string;
  model: string;
  state: 'absent' | 'downloading' | 'present' | 'unloaded' | 'loading' | 'loaded';
  /** Whether this build has the local runtime (cargo feature embed-local). */
  runtime: boolean;
  repo?: string;
  revision?: string;
  path?: string;
  dtype: string;
  threads: number;
  idleUnloadSecs: number;
  arch?: string;
  dimension?: number;
  /** The weights' size in memory while loaded. */
  weightBytes?: number;
  texts?: number;
  queued?: number;
  lastError?: string;
  downloadError?: string;
};

export type VectorIndexStatus = {
  name: string;
  predicate: string;
  dimension: number;
  metric: VectorMetric;
  model?: string;
  state: VectorIndexState;
  /** Build progress (0–1) while building. */
  progress?: number;
  /** What went wrong: `index-failed` or `over-budget`. */
  code?: string;
  message?: string;
  /** The generation the index was built for. */
  generation: string;
  /** Vectors in the generation's base (the packed rows). */
  rows: number;
  /**
   * Changes since the base. Of the inserts, `indexed` are in the graph, which the server
   * adds them to in the background, and `pending` are still searched exactly.
   */
  overlay: {
    inserts: number;
    deletes: number;
    indexed?: number;
    pending?: number;
    overBudget?: boolean;
  };
  skipped: { malformed: number; wrongDimension: number; zeroNorm: number };
  /** `residency`: `heap` (built in this process) or `mmap` (read in place from the file). */
  memory: { segmentBytes: number; hnswBytes: number; residency: string };
  /** Null for an index that is searched exactly. */
  hnsw: {
    m: number;
    efConstruction: number;
    efSearch: number;
    nodes: number;
    layers: number;
  } | null;
  exactThreshold: number;
  /** The index file of a persistent store; `opened`: read from it, not built. */
  files?: { bytes: number; opened: boolean };
  /** `carried`: the graph was carried over from the previous generation. */
  lastBuild?: { at: string; ms: number; rows: number; carried?: boolean };
  /** The embedding worker, for an index that computes its vectors. */
  embedding?: EmbeddingStatus;
};

/** `GET /api/v1/datasets/{ds}/indexes/vector`. */
export type VectorStatus = {
  budgetBytes: number;
  usedBytes: number;
  generation: string;
  indexes: VectorIndexStatus[];
  /** Predicates packed without an index (on their first search). */
  predicates: {
    predicate: string;
    bytes: number;
    malformed: number;
    dimensions: { dimension: number; vectors: number }[];
  }[];
};

/** `POST /api/v1/datasets/{ds}/indexes/vector/{name}/recall`: recall@k of the graph against the exact search. */
export type VectorRecall = {
  k: number;
  samples: number;
  ef: number;
  /** 0–1. */
  recall: number;
  /** Mean milliseconds per search. */
  hnswMs: number;
  exactMs: number;
};

const vectorPath = (ds: string, name?: string) =>
  `/api/v1/datasets/${enc(ds)}/indexes/vector${name == null ? '' : `/${enc(name)}`}`;

/**
 * The vector indexes and packed predicates of a dataset. Servers that predate vector
 * indexes answer 404.
 */
export const vectorStatus = (ds: string, signal?: AbortSignal, retry?: PollRetry) =>
  json<VectorStatus>(vectorPath(ds), { signal, retry, cache: 'no-store' });

/** A vector index the caller can project, with the layouts open to it. */
export type ProjectableIndex = {
  name: string;
  predicate: string;
  dimension: number;
  metric: VectorMetric;
  methods: ('pca' | 'neighbours')[];
};

/**
 * The vector indexes the caller can map. `limited` says that the caller reads part of the
 * dataset, so its maps hold the vectors it may read and use PCA alone.
 */
export const vectorProjections = (ds: string, signal?: AbortSignal) =>
  json<{ limited: boolean; indexes: ProjectableIndex[] }>(
    `/api/v1/datasets/${enc(ds)}/indexes/vector-projections`,
    {
      ...workspaceRead(signal),
      cache: 'no-store',
    },
  );

/** Create or replace an index. Its build is the returned task, and `409` means another index has the predicate. */
export const putVectorIndex = (ds: string, name: string, config: VectorIndexConfig) =>
  json<{ index: VectorIndexStatus; task: Task }>(vectorPath(ds, name), {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(config),
  });

/** Drop an index and its files. */
export const dropVectorIndex = (ds: string, name: string) =>
  json<unknown>(vectorPath(ds, name), { method: 'DELETE' });

/** Build an index again from RDF. */
export const rebuildVectorIndex = (ds: string, name: string) =>
  json<Task>(`${vectorPath(ds, name)}/rebuild`, { method: 'POST' });

/** Embed every selected text of an index again (after its model changed). */
export const reembedVectorIndex = (ds: string, name: string) =>
  json<VectorIndexStatus>(`${vectorPath(ds, name)}/reembed`, {
    method: 'POST',
  });

/** Measure recall@k against the exact search, with stored vectors as the queries. */
export function vectorRecall(
  ds: string,
  name: string,
  opts: { samples?: number; k?: number; ef?: number } = {},
  signal?: AbortSignal,
) {
  const p = new URLSearchParams();
  if (opts.samples != null) p.set('samples', String(opts.samples));
  if (opts.k != null) p.set('k', String(opts.k));
  if (opts.ef != null) p.set('ef', String(opts.ef));
  const q = p.toString();
  return json<VectorRecall>(`${vectorPath(ds, name)}/recall${q ? `?${q}` : ''}`, {
    method: 'POST',
    signal,
  });
}

// --- point-in-time reads, named snapshots and diffs ------------------------------

/** The state a read with `at` saw, from its response headers. */
export type AtInfo = {
  /** canonical selector: `head`, `commit:42`, `time:…`, `snapshot:NAME` */
  selector: string;
  commit: number | null;
  head: number | null;
  /** a past state (the server sent `Memento-Datetime`) */
  historical: boolean;
  /** `Memento-Datetime` as an ISO time, for a past state */
  datetime: string | null;
};

/** The `Sparkles-At` family of headers, or undefined when the read had no `at`. */
export function atInfo(h: Headers): AtInfo | undefined {
  const selector = h.get('Sparkles-At');
  if (!selector) return undefined;
  const num = (v: string | null) => (v != null && /^\d+$/.test(v) ? Number(v) : null);
  const memento = h.get('Memento-Datetime');
  const t = memento ? new Date(memento) : null;
  return {
    selector,
    commit: num(h.get('Sparkles-Commit')),
    head: num(h.get('Sparkles-Head')),
    historical: memento != null,
    datetime: t && !Number.isNaN(t.getTime()) ? t.toISOString() : null,
  };
}

/** A named snapshot: a durable name for a commit that keeps it readable. */
export type NamedSnapshot = {
  name: string;
  /** `snapshot:NAME` */
  ref: string;
  seq: number;
  /** the pinned commit's metadata (null once the catalog no longer has it) */
  commit: Commit | null;
  created: string;
  /** when the pin lapses, or null */
  expires: string | null;
  note: string | null;
  generation: string | null;
  reconstructable: boolean;
};

export type SnapshotList = {
  dataset: string;
  datasetId: string;
  head: number;
  snapshots: NamedSnapshot[];
};

/** `GET /api/v1/datasets/{ds}/snapshots`, sorted by commit then name. */
export const snapshots = (ds: string, signal?: AbortSignal) =>
  json<SnapshotList>(`/api/v1/datasets/${enc(ds)}/snapshots`, {
    ...workspaceRead(signal),
    cache: 'no-store',
  });

/**
 * `POST /api/v1/datasets/{ds}/snapshots`: pin `at` (default the head) as `name`. `expires` is an RFC 3339
 * time or a duration from now (`90s`, `30m`, `12h`, `7d`, `2w`). Creating a name that
 * already pins the same commit succeeds again; another commit is a 409.
 */
export const createSnapshot = (
  ds: string,
  body: { name: string; at?: string; note?: string; expires?: string },
) => json<NamedSnapshot>(`/api/v1/datasets/${enc(ds)}/snapshots`, jsonBody(body));

/** `DELETE /api/v1/datasets/{ds}/snapshots/{name}`; the history only it kept is collected. */
export const deleteSnapshot = (ds: string, name: string) =>
  json<unknown>(`/api/v1/datasets/${enc(ds)}/snapshots/${enc(name)}`, { method: 'DELETE' });

export type Retention = {
  keepCommits: number | null;
  /** seconds, as `"86400s"` */
  keepAge: string | null;
  maxBytes?: number | null;
};

export type PinSchedule = { prefix: string; every: string; keepLast: number };

/** `GET /api/v1/datasets/{ds}/settings/retention`: retained generations, readable commits and retention. */
export type HistoryStatus = {
  dataset: string;
  datasetId: string;
  head: number;
  oldestReconstructable: number | null;
  reconstructable: { from: number; to: number }[];
  bytes: number;
  generations: {
    name: string;
    baseSeq: number;
    endSeq: number;
    bytes: number;
    current: boolean;
    heldBy: string[];
  }[];
  retention: Retention;
  schedules?: PinSchedule[];
  snapshots: number;
  /** The change log's files, null without one; absent on servers that predate it. */
  changeLog?: { enabled: boolean; segments: number; bytes: number; maxBytes: number } | null;
};

export const history = (ds: string, signal?: AbortSignal, retry?: PollRetry) =>
  json<HistoryStatus>(`/api/v1/datasets/${enc(ds)}/settings/retention`, {
    signal,
    retry,
    cache: 'no-store',
  });

/** `PUT /api/v1/datasets/{ds}/settings/retention`: the retention window, and the pin schedules when given. */
export const setHistory = (
  ds: string,
  body: {
    keepCommits?: number | null;
    keepAge?: string | number | null;
    maxBytes?: string | number | null;
    schedules?: PinSchedule[] | null;
  },
) =>
  json<HistoryStatus>(`/api/v1/datasets/${enc(ds)}/settings/retention`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });

export type DiffQuad = {
  op: '+' | '-';
  subject: string;
  predicate: string;
  object: string;
  /** null for the default graph */
  graph: string | null;
};

/** `GET /{ds}/diff`: the net change from one state to another. */
export type Diff = {
  dataset: string;
  datasetId: string;
  from: { selector: string; commit: Commit };
  to: { selector: string; commit: Commit };
  added: number;
  removed: number;
  /** `log` (read from the write-ahead logs), `compare` (state against state) or `same` */
  method: 'log' | 'compare' | 'same';
  /** with `quads`: removals first, then additions */
  quads?: DiffQuad[];
};

export type DiffOptions = {
  /** default: the commit before `to` */
  from?: string;
  /** default: the head */
  to?: string;
  /** an IRI, or `default` */
  graph?: string;
  /** list the changed quads (at most `limit` of them) */
  quads?: boolean;
  limit?: number;
  /** a diff across branches: `from` is read on `fromBranch` (its head by default), `to` on `toBranch` */
  fromBranch?: string;
  toBranch?: string;
  /** only the changes whose subject or object is one of these terms (IRIs or N-Triples) */
  terms?: string[];
  signal?: AbortSignal;
};

/**
 * One group of `GET /{ds}/diff?group=class`: the changes with one subject class, predicate
 * and class or kind of object. IRIs are given without angle brackets.
 */
export type DiffGroup = {
  /** Read at the `to` state for an addition and at the `from` state for a removal. */
  subjectClass: string | null;
  predicate: string;
  /** The object of `rdf:type` is the class it names. */
  object: { class: string | null } | { literal: string } | { iri: true };
  added: number;
  removed: number;
};

/** `GET /{ds}/diff?group=class`: a diff's counts by class, without the quads. */
export type GroupedDiff = Omit<Diff, 'quads'> & {
  group: 'class';
  /** The groups found, of which `groups` lists at most `limit`. */
  groupCount: number;
  truncated: boolean;
  /** The largest groups first. */
  groups: DiffGroup[];
};

/** The most groups a grouped diff lists. */
export const MAX_DIFF_GROUPS = 5000;

function diffParams(opts: DiffOptions): URLSearchParams {
  const p = new URLSearchParams();
  if (opts.from) p.set('from', opts.from);
  if (opts.to) p.set('to', opts.to);
  if (opts.graph) p.set('graph', opts.graph);
  if (opts.quads) p.set('quads', 'true');
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.fromBranch) p.set('fromBranch', opts.fromBranch);
  if (opts.toBranch) p.set('toBranch', opts.toBranch);
  for (const t of opts.terms ?? []) p.append('term', t);
  return p;
}

/** The diff's counts grouped by class (`group=class`): `quads` does not apply. */
export function diffGroups(
  ds: string,
  opts: Omit<DiffOptions, 'quads'> = {},
): Promise<GroupedDiff> {
  const p = diffParams({ ...opts, quads: false });
  p.set('group', 'class');
  return json<GroupedDiff>(`/api/v1/datasets/${enc(ds)}/diff?${p}`, workspaceRead(opts.signal));
}

export function diff(ds: string, opts: DiffOptions = {}): Promise<Diff> {
  const qs = diffParams(opts).toString();
  return json<Diff>(
    `/api/v1/datasets/${enc(ds)}/diff${qs ? `?${qs}` : ''}`,
    workspaceRead(opts.signal),
  );
}

/** `POST /{ds}/sparql/diff`: the rows a SELECT query returns at one state and not the other. */
export type SparqlDiff = {
  dataset: string;
  datasetId: string;
  from: { selector: string; commit: Commit };
  to: { selector: string; commit: Commit };
  vars: string[];
  /** Rows at the earlier and the later state. */
  fromRows: number;
  toRows: number;
  /** Rows both have, counted as a bag. */
  same: number;
  /** Rows only the later state has, and only the earlier one has. */
  added: number;
  removed: number;
  addedRows: Partial<Record<string, Term>>[];
  removedRows: Partial<Record<string, Term>>[];
  /** A list was cut at `limit` rows. */
  truncated: { added: boolean; removed: boolean };
};

export type SparqlDiffOptions = {
  query: string;
  /** The earlier state, as a selector of `at`. */
  from: string;
  /** The later state (default: the head). */
  to?: string;
  /** The most rows listed for each side (default 100). */
  limit?: number;
  reasoning?: boolean;
  signal?: AbortSignal;
};

/** Compare a SELECT query between two states on the server. */
export async function sparqlDiff(ds: string, opts: SparqlDiffOptions): Promise<SparqlDiff> {
  const p = new URLSearchParams({ from: opts.from });
  if (opts.to) p.set('to', opts.to);
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  const response = await request(
    `/api/v1/datasets/${enc(ds)}/sparql/diff?${p}`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/sparql-query', Accept: 'application/json' },
      body: opts.query,
      ...workspaceRead(opts.signal),
    },
    RESULT_BYTES,
  );
  return JSON.parse(await boundedText(response, RESULT_BYTES)) as SparqlDiff;
}

/** One recorded change of `GET /{ds}/history`. */
export type HistoryChange = {
  op: 'add' | 'remove';
  subject: string;
  predicate: string;
  object: string;
  /** null for the default graph */
  graph: string | null;
  commit: number;
  timestamp: string;
  kind: string;
  author?: string;
  message?: string;
};

/** `GET /{ds}/history`: the recorded changes of a range of commits. */
export type HistoryChanges = {
  dataset: string;
  datasetId: string;
  head: number;
  from: number;
  to: number;
  truncated: boolean;
  changes: HistoryChange[];
  /** commits whose changes the change log does not hold */
  unrecorded: {
    from: number;
    to: number;
    reason: 'before-log' | 'bulk' | 'gap';
  }[];
};

export type HistoryOptions = {
  /** N-Triples terms or bare IRIs. A list matches any of its terms. */
  subject?: string | readonly string[];
  predicate?: string | readonly string[];
  object?: string | readonly string[];
  /** an IRI, or `default` */
  graph?: string;
  from?: string;
  to?: string;
  op?: 'add' | 'remove';
  order?: 'asc' | 'desc';
  limit?: number;
  signal?: AbortSignal;
};

export function historyChanges(ds: string, opts: HistoryOptions = {}): Promise<HistoryChanges> {
  const p = new URLSearchParams();
  for (const k of [
    'subject',
    'predicate',
    'object',
    'graph',
    'from',
    'to',
    'op',
    'order',
  ] as const) {
    const v = opts[k];
    if (typeof v === 'string') {
      if (v) p.set(k, v);
    } else for (const term of v ?? []) p.append(k, term);
  }
  if (opts.limit != null) p.set('limit', String(opts.limit));
  const qs = p.toString();
  return json<HistoryChanges>(`/api/v1/datasets/${enc(ds)}/changes${qs ? `?${qs}` : ''}`, {
    ...workspaceRead(opts.signal),
    cache: 'no-store',
  });
}

// ------------------------------------------------------ write-time validation ------

export type GuardStatusName = 'passed' | 'warned' | 'rejected' | 'skipped' | 'bypassed';

/** One validated write (`lastCheck`, `recentRejections`). */
export type ValidationCheck = {
  time: string;
  kind: string;
  status: GuardStatusName;
  strategy: 'full' | 'incremental' | 'none';
  blocking: number;
  /** grandfather mode: the blocking results the write introduced */
  introduced?: number;
  total: number;
  focusNodes?: number;
  /** why the write, or some shape, was validated in full */
  fallback?: string;
  millis: number;
  /** the first result: a SHACL result or a ShEx result-map entry, as JSON */
  first?: Record<string, unknown>;
};

/** The validation state of the head (`null` conforms: unknown). */
export type ValidationBaseline = {
  commit: number;
  conforms: boolean | null;
  blocking: number;
  total: number;
  bySeverity: { violation: number; warning: number; info: number };
  millis: number;
};

export type WriteValidationStatus = {
  mode: 'reject' | 'warn' | 'off';
  shapeCount: number;
  /** ShEx: the associations of the shape map at the last validation */
  associations?: number | null;
  baseline: ValidationBaseline | null;
  lastFullMillis: number | null;
  counters: Record<GuardStatusName, number>;
  warnings: string[];
  /** SHACL: how shapes are validated on a write */
  incremental?: {
    localShapes: number;
    fullShapes: { shape: string; reason: string }[];
  };
  lastCheck?: ValidationCheck | null;
  recentRejections?: ValidationCheck[];
};

export type ValidationSource = {
  graphs?: string[];
  file?: string;
  inline?: string;
  format?: string;
  source?: string;
  sha256?: string;
  copySha256?: string;
  base?: string;
  prefixes?: Record<string, string>;
};

export type ValidationConfig = {
  language?: 'shacl' | 'shex';
  format?: number;
  mode: 'reject' | 'warn' | 'off';
  threshold?: 'violation' | 'warning' | 'info';
  baseline?: 'strict' | 'grandfather';
  includeInferences?: boolean;
  dataGraph?: string | string[];
  shapes?: ValidationSource;
  schema?: ValidationSource;
  shapeMap?: string | Record<string, unknown>[];
  timeoutSeconds?: number;
  reportLimit?: number;
  /** `false` keeps no quality record. */
  record?: boolean;
  updated?: string;
};

export type SingleWriteValidation = {
  language: 'shacl' | 'shex';
  config: ValidationConfig;
  /** Whether the server serves the union of the graphs as the default graph */
  unionDefaultGraph?: boolean;
  status: WriteValidationStatus;
};

export type CombinedWriteValidation = {
  language: 'combined';
  config: { format: 4; guards: ValidationConfig[] };
  unionDefaultGraph?: boolean;
  status: { guards: { language: 'shacl' | 'shex'; status: WriteValidationStatus }[] };
};

export type WriteValidation = SingleWriteValidation | CombinedWriteValidation;

/** Replace the guard configuration after validating it against the head. */
export const setWriteValidation = (
  ds: string,
  config: ValidationConfig | CombinedWriteValidation['config'],
) =>
  json<WriteValidation>(`/api/v1/datasets/${enc(ds)}/settings/validation`, {
    ...jsonBody(config),
    method: 'PUT',
  });

/** Disable write-time validation. */
export const removeWriteValidation = (ds: string) =>
  json<unknown>(`/api/v1/datasets/${enc(ds)}/settings/validation`, { method: 'DELETE' });

/**
 * `GET /api/v1/datasets/{ds}/settings/validation`: the dataset's write-time validation and its status, or null
 * when validation is off.
 */
export async function writeValidation(
  ds: string,
  signal?: AbortSignal,
  retry?: PollRetry,
): Promise<WriteValidation | null> {
  const body = await json<WriteValidation | { config: null }>(
    `/api/v1/datasets/${enc(ds)}/settings/validation`,
    {
      signal,
      retry,
      cache: 'no-store',
    },
  );
  return body && body.config ? (body as WriteValidation) : null;
}

// --- the quality record ---

/** What results are grouped by. An empty path asks for the results without one. */
export type ValidationGroup = { shape: string; component: string; path?: string | null };
type SeverityCounts = { violation: number; warning: number; info: number };
type GroupCount = { group: number; count: number };
type CommitFacts = { time?: string; kind?: string; author?: string; message?: string };

/** A recorded commit, or a gap. `group` is a position in the timeline's `groups`. */
export type ValidationTimelineEntry = CommitFacts & {
  commit: number;
  conforms?: boolean;
  strategy?: 'full' | 'incremental';
  bySeverity?: SeverityCounts;
  byGroup?: GroupCount[];
  introducedCount?: number | null;
  resolvedCount?: number | null;
  introducedByGroup?: GroupCount[];
  truncated?: boolean;
  /** The recorded commit this one is compared with. */
  base?: number;
  /** The last commit observed before this one, when the one before was not. */
  after?: number;
  start?: boolean;
  reconfigured?: boolean;
  backfilled?: boolean;
  /** Commits before this one were not recorded. */
  missedBefore?: boolean;
  gap?: 'bypassed' | 'unrecorded';
};

export type ValidationTimeline = {
  dataset: string;
  language: 'shacl' | 'shex';
  head: number;
  /** The record has the results of the head. */
  current: boolean;
  /** Differs after every change of the record. */
  revision: string;
  /** The first recorded or backfilled commit, whatever the range. */
  firstCommit: number | null;
  /** Where the record of the validated writes begins. */
  recordedFrom: number | null;
  /** The range has earlier entries. */
  more: boolean;
  groups: ValidationGroup[];
  entries: ValidationTimelineEntry[];
};

export type RecordedGroup = ValidationGroup & {
  count: number;
  severity?: string | null;
  /** `after` as in {@link RecordedResult}'s `introducedAfter`. A commit can have an entry for each. */
  introducedIn: (CommitFacts & { commit: number; count: number; after?: number })[];
  introducedInOthers?: number;
  /** Results older than the record. */
  older: number | null;
};

export type RecordedResult = {
  key: string;
  /** Above 1, `result` is one of results that can differ in what the key leaves out. */
  count: number;
  introducedIn: number | null;
  /** The last commit observed without the result, when it is not the one before `introducedIn`. */
  introducedAfter?: number;
  /** Some of the equal results were resolved, and `result` can be one of those. */
  stale?: boolean;
  /** A SHACL result or a ShEx result-map entry, by the record's language. */
  result: ShaclResult | ShexResult;
};

export type ValidationResults = {
  dataset: string;
  language: 'shacl' | 'shex';
  head: number;
  commit: number;
  validated: number;
  origin: number;
  conforms: boolean;
  bySeverity: SeverityCounts;
  /** The state has too many results to follow one by one. */
  truncated: boolean;
  groups: RecordedGroup[];
  total?: number;
  results?: RecordedResult[];
};

export type IntroducedResult = CommitFacts & {
  key: string;
  commit: number | null;
  after?: number | null;
  exact: boolean;
  source: 'record' | 'search' | null;
};

export type IntroducedResults = {
  head: number;
  validations: number;
  /** The group has more older results than one search looks for. */
  more: boolean;
  results: IntroducedResult[];
};

type RecordLanguage = 'shacl' | 'shex' | undefined;

/** `GET /api/v1/datasets/{ds}/validation/timeline`: the latest `limit` recorded commits, oldest first. */
export function validationTimeline(
  ds: string,
  opts: { limit?: number; language?: RecordLanguage; signal?: AbortSignal; retry?: PollRetry } = {},
) {
  const p = new URLSearchParams();
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.language) p.set('language', opts.language);
  const qs = p.toString();
  return json<ValidationTimeline>(
    `/api/v1/datasets/${enc(ds)}/validation/timeline${qs ? `?${qs}` : ''}`,
    {
      signal: opts.signal,
      retry: opts.retry,
      cache: 'no-store',
    },
  );
}

/** `GET /api/v1/datasets/{ds}/validation/results`: the recorded results by group, or one group's results. */
export function validationResults(
  ds: string,
  opts: {
    at?: string;
    group?: ValidationGroup;
    limit?: number;
    language?: RecordLanguage;
    signal?: AbortSignal;
  } = {},
) {
  const p = new URLSearchParams();
  if (opts.at) p.set('at', opts.at);
  if (opts.language) p.set('language', opts.language);
  if (opts.group) {
    p.set('shape', opts.group.shape);
    p.set('component', opts.group.component);
    p.set('path', opts.group.path ?? '');
  }
  if (opts.limit != null) p.set('limit', String(opts.limit));
  const qs = p.toString();
  return json<ValidationResults>(
    `/api/v1/datasets/${enc(ds)}/validation/results${qs ? `?${qs}` : ''}`,
    {
      signal: opts.signal,
      cache: 'no-store',
    },
  );
}

/** Validate the readable commits before the record, as a task. */
export const backfillValidation = (
  ds: string,
  body: { every?: number; language?: RecordLanguage } = {},
) => json<Task>(`/api/v1/datasets/${enc(ds)}/validation/backfill`, jsonBody(body));

/** Search for the commits that introduced a group's older results. A long search is a task. */
export const findIntroduced = (
  ds: string,
  body: { group: ValidationGroup; language?: RecordLanguage },
  signal?: AbortSignal,
) =>
  json<IntroducedResults | Task>(`/api/v1/datasets/${enc(ds)}/validation/introduced`, {
    ...jsonBody(body),
    signal,
  });

/**
 * `GET /api/v1/datasets/{ds}/settings/validation` with the server's union-default flag, which the answer carries
 * with a configuration and without one.
 */
export async function writeValidationState(
  ds: string,
  signal?: AbortSignal,
): Promise<{ validation: WriteValidation | null; unionDefaultGraph: boolean }> {
  const body = await json<(WriteValidation | { config: null }) & { unionDefaultGraph?: boolean }>(
    `/api/v1/datasets/${enc(ds)}/settings/validation`,
    { signal, cache: 'no-store' },
  );
  return {
    validation: body && body.config ? (body as WriteValidation) : null,
    unionDefaultGraph: !!body?.unionDefaultGraph,
  };
}

/**
 * `PUT /api/v1/datasets/{ds}/settings/validation` in warn mode with inline shapes (SHACL Turtle) or an inline ShEx
 * schema and its shape map. It replaces any configuration the dataset has; needs admin.
 */
export function installWarnGuard(
  ds: string,
  g: { language: 'shacl'; shapes: string } | { language: 'shex'; schema: string; shapeMap: string },
): Promise<unknown> {
  const body =
    g.language === 'shacl'
      ? { language: 'shacl', mode: 'warn', shapes: { inline: g.shapes } }
      : {
          language: 'shex',
          mode: 'warn',
          schema: { inline: g.schema, format: 'shexc' },
          shapeMap: g.shapeMap,
        };
  return json(`/api/v1/datasets/${enc(ds)}/settings/validation`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
}

// ------------------------------------------------------------ drafted shapes ------

/** One constraint of a drafted property shape, with what it would exclude. */
export type DraftConstraint = {
  component: string;
  value: number | string | string[] | boolean;
  applicable: number;
  satisfied: number;
  excluded: number;
};

export type DraftProperty = {
  path: string;
  /** The values are the subjects that point at the instance over `path`. */
  inverse?: boolean;
  /** A sequence path: the values of `then` at the values of `path`. */
  then?: string;
  instances: number;
  maxValues: number;
  constraints: DraftConstraint[];
  rejected: DraftConstraint[];
};

export type DraftShape = {
  shape: string;
  class: string;
  instances: number;
  closed: boolean;
  properties: DraftProperty[];
};

/** `GET /api/v1/datasets/{ds}/schema/shapes` (JSON): shapes drafted from the data. */
export type ShapesDraft = {
  draftFormat: number;
  dataset: string;
  snapshot: { version: number; generation: string; computedAt: string };
  selection: { graph: string; reasoning: boolean };
  options: {
    support: number;
    minInstances: number;
    maxIn: number;
    maxCount: number;
    maxInverse: number;
    closed: boolean;
    base: string;
    classes: string[];
  };
  totals: {
    shapes: number;
    propertyShapes: number;
    constraints: number;
    rejected: number;
    skippedClasses: number;
  };
  shapes: DraftShape[];
  /** The shapes graph in Turtle. */
  shacl: string;
  /** The shapes graph in the SHACL Compact Syntax. */
  shaclc: string;
  /** The ShEx schema in ShExC. */
  shex: string;
  /** The query shape map of the ShEx schema. */
  shapeMap: string;
};

export type DraftOptions = {
  support?: number;
  closed?: boolean;
  graph?: string;
  reasoning?: boolean;
  classes?: string[];
  signal?: AbortSignal;
};

/** The URL of a draft request. */
export function draftShapesPath(ds: string, opts: DraftOptions = {}): string {
  const p = new URLSearchParams();
  if (opts.support != null && opts.support !== 1) p.set('support', String(opts.support));
  if (opts.closed) p.set('closed', 'true');
  if (opts.graph && opts.graph !== 'default') p.set('graph', opts.graph);
  if (opts.reasoning) p.set('reasoning', 'true');
  for (const c of opts.classes ?? []) p.append('class', c);
  const s = p.toString();
  return `/api/v1/datasets/${enc(ds)}/schema/shapes${s ? `?${s}` : ''}`;
}

export const draftShapes = (ds: string, opts: DraftOptions = {}) =>
  json<ShapesDraft>(draftShapesPath(ds, opts), {
    signal: opts.signal,
    cache: 'no-store',
  });

// ------------------------------------------------- class profiles, schema diffs ------

/** One predicate the instances of a class use. */
export type ProfileProperty = {
  predicate: string;
  /** Instances with at least one value. */
  instances: number;
  triples: number;
  minPerInstance: number;
  maxPerInstance: number;
  objects: {
    iri?: number;
    blank?: number;
    tripleTerm?: number;
    literals?: { datatype: string; triples: number }[];
  };
  /** The classes of the IRI and blank-node values, most triples first. */
  objectClasses: { class: string; triples: number }[];
};

/** The profile of one class: the predicates its instances use, and those that point at them. */
export type ClassProfile = {
  class: string;
  builtin: boolean;
  instances: number;
  properties: ProfileProperty[];
  incoming: { predicate: string; triples: number; instances: number }[];
};

/** `GET /api/v1/datasets/{ds}/schema/profiles`. */
export type ClassProfiles = {
  profileFormat: number;
  snapshot: SchemaSnapshot;
  selection: { graph: string; reasoning: boolean };
  classes: ClassProfile[];
};

export type ProfileOptions = {
  graph?: string;
  reasoning?: boolean;
  classes?: string[];
  /** Read the state at a commit, time or snapshot. */
  at?: string;
  signal?: AbortSignal;
};

/** The URL of a profiles request. */
export function schemaProfilesPath(ds: string, opts: ProfileOptions = {}): string {
  const p = new URLSearchParams();
  if (opts.at) p.set('at', opts.at);
  if (opts.graph && opts.graph !== 'default') p.set('graph', opts.graph);
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  for (const c of opts.classes ?? []) p.append('class', c);
  const s = p.toString();
  return `/api/v1/datasets/${enc(ds)}/schema/profiles${s ? `?${s}` : ''}`;
}

export const schemaProfiles = (ds: string, opts: ProfileOptions = {}) =>
  json<ClassProfiles>(schemaProfilesPath(ds, opts), {
    ...workspaceRead(opts.signal),
    cache: 'no-store',
  });

// ------------------------------------------------------------ graph overview ------

/** How `POST /api/v1/datasets/{ds}/graph/groups` groups a set. */
export type GroupsBy =
  | 'auto'
  | 'members'
  | { community: string }
  | { property: string; buckets?: number }
  /** The GraphRAG community hierarchy (C22): the whole dataset at `level`, 0 by default. */
  | { reports: { level?: number } };

export type GroupsRequest = {
  /** Absent only with `by: { reports }`, which groups the whole dataset. */
  within?: { class: string } | { group: string };
  by?: GroupsBy;
  limit?: number;
  at?: string;
};

/** A report's review status (C22 §4). */
export type GroupReportStatus = 'unreviewed' | 'reviewed' | 'rejected' | 'stale' | 'failed';

/** One group of an answer, with its first members. */
export type GraphGroup = {
  id: string;
  label: string;
  size: number;
  top: { iri: string; label?: string }[];
  /** A GraphRAG community group: the community, null for the members it alone holds. */
  community?: string | null;
  level?: number;
  /** The communities one level below. */
  children?: number;
  /** The community's report, null when it has none yet. */
  report?: { iri: string; title: string | null; status: GroupReportStatus | null } | null;
  /** The members that no community below holds. */
  folded?: boolean;
};

/**
 * `POST /api/v1/datasets/{ds}/graph/groups`. An edge's ends are `g:` and a group id, `c:` and a class
 * IRI, or `m:` and a member IRI.
 */
export type GroupsAnswer = {
  commit: number;
  within: {
    class?: string;
    group?: string;
    size: number;
    /**
     * A GraphRAG grouping: its reports graph, absent when the caller may not read it or the
     * server withholds it, and the level the dataset opened at.
     */
    reports?: { graph?: string; level: number };
    community?: string;
    level?: number;
    title?: string;
    folded?: boolean;
  };
  grouping: {
    kind: 'members' | 'values' | 'ranges' | 'communities' | 'reports';
    predicate: string | null;
    level?: number;
  };
  communities: boolean;
  groups: GraphGroup[];
  members?: { iri: string; label?: string; class?: string }[];
  edges: { source: string; target: string; predicate: string | null; count: number }[];
  truncated: boolean;
  note?: string;
  /** A GraphRAG grouping: false when the caller may not read the reports or none exist. */
  available?: boolean;
  unavailable?: 'access' | 'none';
  reason?: string;
  levels?: { level: number; communities: number }[];
};

export const graphGroups = (ds: string, req: GroupsRequest, signal?: AbortSignal) =>
  json<GroupsAnswer>(`/api/v1/datasets/${enc(ds)}/graph/groups`, {
    ...jsonBody(req),
    ...workspaceRead(signal),
  });

// ------------------------------------------------------------------- facets ------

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

// ------------------------------------------------------------ stored queries ------

export type StoredParamType =
  | 'iri'
  | 'string'
  | 'integer'
  | 'decimal'
  | 'double'
  | 'boolean'
  | 'date'
  | 'dateTime'
  | 'literal'
  | 'term';

export type StoredParam = {
  type: StoredParamType;
  description?: string;
  default?: string | number | boolean;
  required?: boolean;
  datatype?: string;
  language?: string;
  enum?: (string | number | boolean)[];
};

/** The definition a client stores (`PUT /api/v1/datasets/{ds}/stored-queries/{name}`). */
export type StoredDefinition = {
  query: string;
  description?: string;
  parameters?: Record<string, StoredParam>;
  results?: string;
  mcp?: boolean;
  /** Example questions the query answers (C17), at most 20. */
  questions?: string[];
};

export type StoredVersion = {
  version: number;
  parent?: number;
  created: string;
  author?: string;
  message?: string;
  datasetCommit?: number;
  digest: string;
};

/** A stored query as `GET /api/v1/datasets/{ds}/stored-queries/{name}` answers (listings leave out `query`). */
export type StoredQuery = Omit<StoredDefinition, 'query'> & {
  query?: string;
  name: string;
  kind?: QueryType | 'UPDATE';
  mcp: boolean;
  version: StoredVersion;
  /** `dataset` (the default) for every reader, `private` for its owner and the admins. */
  visibility?: 'dataset' | 'private';
  /** The owner of a private definition, such as `user:bob`. */
  owner?: string;
};

export type StoredQueryCatalog = {
  queries: StoredQuery[];
  /** Why the server could not read its catalog. It then lists no queries. */
  warning?: string;
};

export async function storedQueryCatalog(
  ds: string,
  signal?: AbortSignal,
  beforeSend?: () => void,
): Promise<StoredQueryCatalog> {
  const body = await json<StoredQueryCatalog>(`/api/v1/datasets/${enc(ds)}/stored-queries`, {
    ...workspaceRead(signal),
    beforeSend,
    cache: 'no-store',
  });
  return { queries: body?.queries ?? [], warning: body?.warning };
}

export const storedQueries = async (ds: string, signal?: AbortSignal, beforeSend?: () => void) =>
  (await storedQueryCatalog(ds, signal, beforeSend)).queries;

/** A definition with its text: the latest version, or an older one while it is kept. */
export const storedQuery = (
  ds: string,
  name: string,
  opts: { version?: number; signal?: AbortSignal; beforeSend?: () => void } = {},
) =>
  json<StoredQuery>(
    `/api/v1/datasets/${enc(ds)}/stored-queries/${enc(name)}${opts.version == null ? '' : `?version=${opts.version}`}`,
    { ...workspaceRead(opts.signal), beforeSend: opts.beforeSend, cache: 'no-store' },
  );

export const putStoredQuery = (ds: string, name: string, def: StoredDefinition) =>
  json<StoredQuery & { changed: boolean }>(
    `/api/v1/datasets/${enc(ds)}/stored-queries/${enc(name)}`,
    {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(def),
    },
  );

export async function deleteStoredQuery(ds: string, name: string): Promise<void> {
  await request(`/api/v1/datasets/${enc(ds)}/stored-queries/${enc(name)}`, { method: 'DELETE' });
}

/**
 * Run a stored query with parameter values (a form body) and get the rich UI result
 * format, as `query` does.
 */
export async function runStoredQuery(
  ds: string,
  name: string,
  values: Record<string, string>,
  opts: QueryOptions = {},
): Promise<SparklesResult> {
  return (await queryWithReplay(ds, { name, values }, opts)).result;
}

// --- vector index projections (U11 Phase 3) ------------------------------------

/** `POST /api/v1/datasets/{ds}/indexes/vector/{name}/projection`: compute a projection, or start its task. */
export async function computeProjection(
  ds: string,
  index: string,
  method: 'pca' | 'neighbours',
  opts: { seed?: number; iterations?: number; signal?: AbortSignal } = {},
): Promise<{ task: Task } | { head: Record<string, unknown> }> {
  const body: Record<string, number> = {};
  if (opts.seed != null) body.seed = opts.seed;
  if (opts.iterations != null) body.iterations = opts.iterations;
  const res = await request(
    `/api/v1/datasets/${enc(ds)}/indexes/vector/${enc(index)}/projection?method=${method}`,
    {
      ...jsonBody(body),
      signal: opts.signal,
    },
  );
  const j = await res.json();
  return res.status === 202 ? { task: j as Task } : { head: j };
}

/**
 * `GET /api/v1/datasets/{ds}/indexes/vector/{name}/projection` in the binary points format: the kept projection,
 * in a region and coloured by a predicate when given.
 */
export async function vectorProjection(
  ds: string,
  index: string,
  opts: {
    method?: 'pca' | 'neighbours';
    bbox?: [number, number, number, number];
    limit?: number;
    colour?: string;
    signal?: AbortSignal;
  } = {},
): Promise<Projection> {
  const p = new URLSearchParams();
  if (opts.method) p.set('method', opts.method);
  if (opts.bbox) p.set('bbox', opts.bbox.join(','));
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.colour) p.set('colour', opts.colour);
  const q = p.size ? `?${p}` : '';
  const res = await request(
    `/api/v1/datasets/${enc(ds)}/indexes/vector/${enc(index)}/projection${q}`,
    {
      headers: { Accept: 'application/x-sparkles-points' },
      signal: opts.signal,
    },
  );
  return parsePoints(await res.arrayBuffer());
}
