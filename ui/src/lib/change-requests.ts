// Vocabulary governance and change requests (ROADMAP item 627,
// docs/specs/U12-ontology-workbench/SPEC.md, docs/API.md#change-requests): a governed
// vocabulary puts a protected release branch under review, editors open change requests
// from source branches, reviewers and approvers review them at the source's head, and an
// approver merges an approved one. The server decides every role and access question and
// answers only what the caller may read, so the UI never filters for access itself.
import { json } from './api';

export type VocabularyRole = 'editor' | 'reviewer' | 'approver';
export type RequestStatus = 'draft' | 'review' | 'merged' | 'rejected';
export type RequestState = RequestStatus | 'approved';
export type Verdict = 'approve' | 'changes' | 'comment';

export type Stamp = { by: string; at: string };

export type Vocabulary = {
  id: string;
  title: string;
  dataset: string;
  /** null once the release branch is gone */
  branch: string | null;
  branchId: string;
  graphs: string[];
  editors: string[];
  reviewers: string[];
  approvers: string[];
  requiredApprovals: number;
  revision: number;
  created: Stamp;
  modified: Stamp;
  yourRoles: VocabularyRole[];
};

export type RequestEvent = {
  kind: 'created' | 'edited' | 'status' | 'review' | 'merged';
  by: string;
  at: string;
  verdict?: Verdict;
  role?: VocabularyRole;
  head?: number;
  revision?: number;
  via?: string;
  status?: RequestStatus;
  body?: string;
  commit?: number;
};

export type Approvals = {
  approvedBy: string[];
  changesBy: string[];
  required: number;
  approved: boolean;
};

export type ChangeRequest = {
  id: string;
  vocabulary: string;
  dataset: string;
  source: string;
  sourceId: string;
  sourceHead: number | null;
  sourceGone: boolean;
  target: string | null;
  targetId: string;
  title: string;
  description: string;
  author: string;
  created: string;
  updated: string;
  status: RequestStatus;
  state: RequestState;
  approvals: Approvals;
  merging: boolean;
  unreadable?: boolean;
  mergedCommit?: number | null;
  yourRoles: VocabularyRole[];
  eventCount: number;
  events?: RequestEvent[];
};

export type ChangeRequestList = {
  changeRequests: ChangeRequest[];
  next: string | null;
  partial?: boolean;
};

export type StateFilter = RequestState | 'open';

const enc = encodeURIComponent;
/** Runs right before a write goes out, and stops it by throwing. */
type Guard = () => void;
const post = (body: unknown, beforeSend?: Guard, method = 'POST') => ({
  method,
  beforeSend,
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
});

export const listVocabularies = (ds: string, signal?: AbortSignal) =>
  json<{ vocabularies: Vocabulary[] }>(`/api/v1/datasets/${enc(ds)}/vocabularies`, { signal });

/** A page of requests, newest first: `after` is the previous page's `next`. */
export function listRequests(
  ds: string,
  f: { vocabulary?: string; state?: StateFilter; after?: string; limit?: number } = {},
  signal?: AbortSignal,
) {
  const q = new URLSearchParams();
  for (const [k, v] of Object.entries(f)) if (v != null && v !== '') q.set(k, String(v));
  const t = q.toString();
  return json<ChangeRequestList>(`/api/v1/datasets/${enc(ds)}/change-requests${t ? `?${t}` : ''}`, {
    signal,
  });
}

export const getRequest = (ds: string, id: string, signal?: AbortSignal) =>
  json<ChangeRequest>(`/api/v1/datasets/${enc(ds)}/change-requests/${enc(id)}`, { signal });

export const createRequest = (
  ds: string,
  r: { vocabulary: string; source: string; title: string; description?: string; review?: boolean },
  beforeSend?: Guard,
) => json<ChangeRequest>(`/api/v1/datasets/${enc(ds)}/change-requests`, post(r, beforeSend));

export const updateRequest = (
  ds: string,
  id: string,
  p: { title?: string; description?: string; status?: RequestStatus },
  beforeSend?: Guard,
) =>
  json<ChangeRequest>(
    `/api/v1/datasets/${enc(ds)}/change-requests/${enc(id)}`,
    post(p, beforeSend, 'PATCH'),
  );

/** A review; an approval names the source head the reviewer read. */
export const reviewRequest = (
  ds: string,
  id: string,
  r: { verdict: Verdict; body?: string; head?: number },
  beforeSend?: Guard,
) =>
  json<ChangeRequest>(
    `/api/v1/datasets/${enc(ds)}/change-requests/${enc(id)}/reviews`,
    post(r, beforeSend),
  );

export const mergeRequest = (
  ds: string,
  id: string,
  m: { message?: string; expect: { target: number } },
  beforeSend?: Guard,
) =>
  json<unknown>(
    `/api/v1/datasets/${enc(ds)}/change-requests/${enc(id)}/merge`,
    post(m, beforeSend),
  );

/** How a state reads. */
export function stateLabel(s: RequestState): string {
  return {
    draft: 'Draft',
    review: 'In review',
    approved: 'Approved',
    merged: 'Merged',
    rejected: 'Rejected',
  }[s];
}

/** "1 of 2 approvals", and who asks for changes. */
export function approvalText(a: Approvals): string {
  const need = Math.max(1, a.required);
  const base = `${a.approvedBy.length} of ${need} ${need === 1 ? 'approval' : 'approvals'}`;
  return a.changesBy.length ? `${base}, changes asked by ${a.changesBy.join(', ')}` : base;
}

export type Actions = {
  /** comment, as any role or the author */
  comment: boolean;
  /** approve and ask for changes */
  review: boolean;
  /** approve: a reviewing role, not the author */
  approve: boolean;
  merge: boolean;
  reject: boolean;
  /** move between draft and review, and withdraw */
  author: boolean;
};

/** Whether another page of change requests can be loaded from `next`. */
export const hasMore = (next: string | null): boolean => next != null;

/**
 * What the caller may try on request `r` as user `me`, from its roles. The server still
 * decides, and its grants may refuse an action these allow.
 */
export function actions(r: ChangeRequest, me: string | null): Actions {
  const roles = new Set(r.yourRoles);
  const open = (r.status === 'draft' || r.status === 'review') && !r.merging;
  const reviewing = roles.has('reviewer') || roles.has('approver');
  const isAuthor = !!me && r.author === me;
  const author = isAuthor && roles.has('editor');
  const inReview = open && r.status === 'review' && !r.sourceGone;
  return {
    comment: open && (reviewing || roles.has('editor') || isAuthor),
    review: inReview && reviewing,
    approve: inReview && reviewing && r.author !== me && r.sourceHead != null && !r.unreadable,
    merge: r.state === 'approved' && roles.has('approver') && !r.merging,
    reject: open && roles.has('approver'),
    author: open && author,
  };
}

/** One history entry as a sentence. */
export function eventText(e: RequestEvent): string {
  switch (e.kind) {
    case 'created':
      return `${e.by} opened the request`;
    case 'edited':
      return `${e.by} edited the title or description`;
    case 'status':
      return `${e.by} moved it to ${e.status ? stateLabel(e.status).toLowerCase() : 'another state'}`;
    case 'merged':
      return e.commit != null
        ? `${e.by} merged source commit ${e.head} as commit ${e.commit}`
        : `${e.by} merged source commit ${e.head}`;
    case 'review': {
      const at = e.head != null ? ` at commit ${e.head}` : '';
      if (e.verdict === 'approve') return `${e.by} approved${at}`;
      if (e.verdict === 'changes') return `${e.by} asked for changes${at}`;
      return `${e.by} commented`;
    }
  }
}

/** The key that names the caller in roles and history, as the server forms it. */
export function identityOf(
  who: { authEnabled: boolean; principal: { kind: string; name?: string; owner?: string } } | null,
): string | null {
  if (!who) return null;
  const p = who.principal;
  if (p.kind === 'local') return 'local';
  if (p.kind === 'token') return p.owner ?? null;
  if (p.kind === 'anonymous' || !p.name) return null;
  return `${p.kind}:${p.name}`;
}
