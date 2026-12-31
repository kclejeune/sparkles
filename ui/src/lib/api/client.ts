import { CSRF_HEADER, needsCsrf } from '../auth';
import { branchPath } from '../branches';
import { deploymentPath } from '../deployment';
import { fmtBytes, fmtInt } from '../format';
import type { PollRetry } from '../poll';

export type BudgetKind =
  | 'rows'
  | 'memory'
  | 'result-bytes'
  | 'decompressed-bytes'
  | 'outbound-bytes'
  | 'rows-produced'
  | 'dataset-bytes';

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

export const enc = encodeURIComponent;

export async function toError(res: Response, maxBytes?: number): Promise<ApiError> {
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
export async function csrfFor(method: string | undefined): Promise<string | undefined> {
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

export type ApiRequestInit = RequestInit & {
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

export const jsonBody = (body: unknown): RequestInit => ({
  method: 'POST',
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
});
