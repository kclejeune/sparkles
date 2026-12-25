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
 * The caller's query `id` on `target`, or undefined once it has ended. It reads the list,
 * since asking for one query that has just ended is a 404.
 */
export async function runningQuery(target: string, id: string, signal?: AbortSignal) {
  const { name, branch } = splitTarget(target);
  return (await listRunning(name, signal)).find(
    (q) => q.id === id && (q.branch || MAIN) === branch,
  );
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
