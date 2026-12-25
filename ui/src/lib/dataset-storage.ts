// What the Storage page says about a dataset's files: sizes that keep "not reported" apart
// from zero, and long lists cut with a count.

import type { Branch, DatasetStats } from './api';
import { fmtBytes } from './format';

export const NOT_REPORTED = 'Not reported';

/** A size, or that the server gave none. */
export const sizeText = (bytes: number | null | undefined) =>
  bytes == null ? NOT_REPORTED : fmtBytes(bytes);

/** Whether the dataset lives in memory; null when the server does not say. */
export function inMemory(
  type: 'persistent' | 'mem' | undefined,
  stats: Pick<DatasetStats, 'quota'> | null,
): boolean | null {
  if (type) return type === 'mem';
  // persistent datasets always have a quota document
  return stats?.quota === undefined ? null : stats.quota === null;
}

export type QuotaUse = {
  used: string;
  limit: string;
  /** Percent of the quota, null without a limit. */
  share: number | null;
  full: boolean;
};

/** A dataset's bytes on disk against its quota; null when the server reports neither. */
export function quotaUse(stats: Pick<DatasetStats, 'quota'>): QuotaUse | null {
  const q = stats.quota;
  if (!q) return null;
  const share = q.maxBytes ? Math.round((100 * q.usedBytes) / q.maxBytes) : null;
  return {
    used: fmtBytes(q.usedBytes),
    limit: q.maxBytes == null ? 'No quota' : fmtBytes(q.maxBytes),
    share,
    full: q.maxBytes != null && q.usedBytes >= q.maxBytes,
  };
}

/** Rows a table shows before it asks. */
export const ROW_CAP = 50;

/** The first `cap` rows of a list and how many stay out. */
export function capped<T>(list: readonly T[], all: boolean, cap = ROW_CAP) {
  const rows = all ? list : list.slice(0, cap);
  return { rows, hidden: list.length - rows.length };
}

/** `main` first, then the branches by the bytes only they use. A broken one has no sizes. */
export function branchesBySize(list: readonly Branch[]): Branch[] {
  const own = (b: Branch) => (b.broken ? -1 : (b.storage?.ownBytes ?? -1));
  return [...list].sort(
    (a, b) =>
      Number(b.name === 'main') - Number(a.name === 'main') ||
      own(b) - own(a) ||
      a.name.localeCompare(b.name),
  );
}

/** Where a branch reads its index from. */
export function indexText(b: Pick<Branch, 'storage' | 'upstream' | 'broken'>): string {
  if (b.broken) return 'Unreadable';
  if (b.storage?.linked === undefined) return NOT_REPORTED;
  return b.storage.linked ? `Shares files of ${b.upstream ?? 'its upstream'}` : 'Its own files';
}
