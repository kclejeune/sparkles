import type { CommitGraphPage } from '../commit-graph';
import type { GateVerdict } from '../merge-gate';
import type { PollRetry } from '../poll';
import { enc, json, jsonBody, request, workspaceRead } from './client';
import type { Commit } from './commits';
import type { DiffQuad } from './history';
import type { EntailmentDiff } from './reasoning';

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
