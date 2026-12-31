import { enc, json, workspaceRead } from './client';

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
