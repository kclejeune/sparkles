// What the Storage page says about a dataset's segment tier (`GET /$/tiering/{ds}`).

import type { TieringStatus } from './api';
import { fmtBytes, fmtCount } from './format';

/** Why nothing of the current generation can move, in words. */
const BLOCKED: Record<string, string> = {
  memory: 'the dataset lives in memory',
  format: 'the index is in a format whose files stay local',
  linked: 'the branch reads the index of its parent',
  runs: 'the index has runs that a compaction has yet to merge',
};

/** Why a transfer waits, in words. */
const DEFERRED: Record<string, string> = {
  backoff: 'waiting after a transfer that did not finish',
  replica: 'a replica keeps its index local',
  restore: 'waiting for a restore',
  compaction: 'waiting for a compaction',
  'bulk-load': 'waiting for a bulk load',
  'running-limit': 'waiting for another dataset’s transfer',
  slots: 'waiting for a free task slot',
  'read-only': 'a read-only server moves no files',
};

/** A short state label and one line of detail. */
export function tieringSummary(t: TieringStatus): { label: string; detail: string } {
  const left = `${fmtCount(t.pendingRanges, 'range')} (${fmtBytes(t.pendingBytes)}) to move`;
  switch (t.state) {
    case 'off':
      return { label: 'off', detail: 'this server keeps every index file on local disk' };
    case 'blocked':
      return {
        label: 'local',
        detail: BLOCKED[t.blocker ?? ''] ?? t.blocker ?? 'nothing of this index can move',
      };
    case 'running':
      return { label: 'running', detail: left };
    case 'pending':
      return { label: 'due', detail: left };
    case 'deferred':
      return {
        label: 'waiting',
        detail: DEFERRED[t.deferred ?? ''] ?? t.deferredDetail ?? t.deferred ?? '',
      };
    default: {
      const large = `${fmtCount(t.oversizedRanges, 'range')} (${fmtBytes(t.oversizedBytes)})`;
      return {
        label: 'on',
        detail:
          'every range that can move is in the bucket' +
          (t.oversizedRanges > 0 ? `; too large for the segment cache: ${large}` : ''),
      };
    }
  }
}

/** The last transfer in one line, or null when there was none since the server started. */
export function lastTransfer(t: TieringStatus): string | null {
  const l = t.last;
  if (!l) return null;
  const moved = `${fmtCount(l.ranges, 'range')} (${fmtBytes(l.bytes)})`;
  if (l.outcome === 'done') return `last transfer moved ${moved} in ${l.seconds.toFixed(2)} s`;
  if (l.outcome === 'superseded')
    return `last transfer moved ${moved} before the index or the dataset’s role changed`;
  return `last transfer ${l.outcome} after ${moved}${l.error ? `: ${l.error}` : ''}`;
}
