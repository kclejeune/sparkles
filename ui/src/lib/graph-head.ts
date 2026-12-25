// How far a dataset's graph has moved, to tell a report or an answer that was made from an
// earlier commit. A GraphRAG build and a review write their own commits after the one they
// read, so those never make a report stale (docs/API.md "GraphRAG").

import * as api from './api';

/** The newest commits of a branch, reduced to when its data last changed. */
export type GraphHead = {
  head: number;
  /** The newest commit seen that is not GraphRAG's own, or -1 when none was seen. */
  changedAt: number;
  /** No commit after this one can have changed the data. Above `changedAt` when unsure. */
  changedBy: number;
};

export type Freshness = 'current' | 'stale' | 'unknown';

const PAGE = 20;
const MAX_PAGES = 5;

/** Read back from the head to the newest commit that is not GraphRAG's own. */
export async function readGraphHead(target: string, signal?: AbortSignal): Promise<GraphHead> {
  let page = await api.commits(target, { limit: PAGE, signal });
  const head = page.head;
  // the list lags the log after a write error, and a commit it lacks may be a data commit
  const lagging = !page.complete && (page.commits[0]?.seq ?? -1) < head;
  let changedBy = head;
  for (let i = 0; ; i++) {
    const data = page.commits.find((c) => c.kind !== 'graphrag');
    if (data) return { head, changedAt: data.seq, changedBy: lagging ? head : data.seq };
    const oldest = page.commits.at(-1)?.seq;
    if (oldest == null) break;
    if (!lagging) changedBy = oldest - 1;
    if (!page.next || i + 1 >= MAX_PAGES) break;
    page = await api.commits(target, { limit: PAGE, before: oldest, signal });
  }
  return { head, changedAt: -1, changedBy };
}

/** Whether the data changed after commit `built`. */
export function freshness(built: number | null | undefined, g: GraphHead | null): Freshness {
  // a commit past the head belongs to another history, such as a dataset made again
  if (built == null || !g || built > g.head) return 'unknown';
  if (g.changedAt > built) return 'stale';
  return g.changedBy <= built ? 'current' : 'unknown';
}

const SHARED_MS = 2000;
const shared = new Map<string, { at: number; read: Promise<unknown> }>();

/** One read for the badges of a page that ask for the same `parts` together. */
export function sharedRead<T>(parts: unknown[], start: () => Promise<T>): Promise<T> {
  const key = JSON.stringify(parts);
  const now = Date.now();
  for (const [k, v] of shared) if (now - v.at > SHARED_MS) shared.delete(k);
  const held = shared.get(key);
  if (held) return held.read as Promise<T>;
  const read = start();
  shared.set(key, { at: now, read });
  read.catch(() => {
    if (shared.get(key)?.read === read) shared.delete(key);
  });
  return read;
}

/**
 * `readGraphHead` shared between badges. `who` keeps the readers of different principals
 * apart, and `seen` is what the page knows of the dataset (its id and head), so a read from
 * before a newly seen commit is not used again.
 */
export const sharedGraphHead = (target: string, who: string, seen = ''): Promise<GraphHead> =>
  sharedRead(['head', who, target, seen], () => readGraphHead(target));
