// The queries a server is running now (`GET /$/running`), with their live progress.
// The server never reports their text.

import { json } from './api';
import { MAIN, splitTarget } from './branches';
import { fmtBytes, fmtMs } from './format';

const enc = encodeURIComponent;

export type RunningQuery = {
  id: string;
  /** Selects one query when several share an id. */
  registration: string;
  principal: string;
  branch: string;
  elapsedMs: number;
  state: string;
  // An older server reports none of the members below, and a query without a limit
  // leaves that limit out.
  phase?: string;
  rowsEmitted?: number;
  memoryBytes?: number;
  memoryLimitBytes?: number;
  timeoutMs?: number;
};

export function listRunning(dataset: string, signal?: AbortSignal) {
  return json<RunningQuery[]>('/$/running?dataset=' + enc(dataset), {
    signal,
    cache: 'no-store',
  });
}

/**
 * The id that the server lists a read under. The server's own answer decides, since it
 * assigns a fresh id when another running query of the scope holds the requested one.
 * Until that answer arrives, only the requested id is known.
 */
export const followedId = (queryId: string | undefined, requestId: string | undefined) =>
  queryId ?? requestId;

/**
 * A reader of the query `id` on `target`, which answers undefined once the query has
 * ended. It reads the list, since asking for one query that has just ended is a 404.
 *
 * An id is unique only within one access scope, and an administrator sees the queries of
 * every scope. Once one query has matched alone, the reader keeps to that execution's
 * registration, whatever other queries take the id later. If several match before that,
 * nothing tells which one is the caller's, and the last one left may be another's. The
 * reader then answers undefined for good, and only a reader of another id can resolve it.
 */
export function followQuery(target: string, id: string) {
  const { name, branch } = splitTarget(target);
  let registration: string | undefined;
  let ambiguous = false;
  return async (signal?: AbortSignal): Promise<RunningQuery | undefined> => {
    if (ambiguous) return undefined;
    const matches = (await listRunning(name, signal)).filter(
      (q) =>
        q.id === id &&
        (q.branch || MAIN) === branch &&
        (registration === undefined || q.registration === registration),
    );
    ambiguous = matches.length > 1;
    if (matches.length !== 1) return undefined;
    registration = matches[0].registration;
    return matches[0];
  };
}

/** A figure beside its limit. `ratio` is absent without a limit to draw it against. */
export type Usage = { text: string; ratio?: number };

export function usage(
  value: number | undefined,
  limit: number | undefined,
  show: (n: number) => string,
): Usage | undefined {
  if (value == null) return undefined;
  if (!limit) return { text: show(value) };
  return { text: `${show(value)} / ${show(limit)}`, ratio: Math.min(1, value / limit) };
}

export const memoryUsage = (q: RunningQuery) => usage(q.memoryBytes, q.memoryLimitBytes, fmtBytes);

/** The elapsed time counts from the request, and the limit from the start of execution. */
export const timeUsage = (q: RunningQuery) => usage(q.elapsedMs, q.timeoutMs, fmtMs);
