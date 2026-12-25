import { describe, expect, it } from 'vitest';
import type { TieringStatus } from './api';
import { lastTransfer, tieringSummary } from './tiering';

const base: TieringStatus = {
  dataset: 'books',
  configured: true,
  state: 'idle',
  generation: 'gen-0003',
  tieredRanges: 5,
  tieredBytes: 5 * 1024 * 1024,
  pendingRanges: 0,
  pendingBytes: 0,
  oversizedRanges: 0,
  oversizedBytes: 0,
  failures: 0,
};
const last = {
  startedAt: '2026-10-01T10:00:00.000Z',
  finishedAt: '2026-10-01T10:00:02.000Z',
  seconds: 2,
  outcome: 'done' as const,
  ranges: 1,
  bytes: 2048,
};

describe('the segment tier', () => {
  it('summarizes each state', () => {
    expect(tieringSummary(base).label).toBe('on');
    expect(tieringSummary({ ...base, configured: false, state: 'off' }).label).toBe('off');
    expect(tieringSummary({ ...base, state: 'blocked', blocker: 'memory' })).toEqual({
      label: 'local',
      detail: 'the dataset lives in memory',
    });
    expect(tieringSummary({ ...base, oversizedRanges: 1, oversizedBytes: 4096 }).detail).toBe(
      'every range that can move is in the bucket; too large for the segment cache: 1 range (4.0 KiB)',
    );
    const pending = { ...base, pendingRanges: 2, pendingBytes: 4096 };
    expect(tieringSummary({ ...pending, state: 'pending' })).toEqual({
      label: 'due',
      detail: '2 ranges (4.0 KiB) to move',
    });
    expect(tieringSummary({ ...pending, state: 'deferred', deferred: 'slots' }).detail).toBe(
      'waiting for a free task slot',
    );
  });

  it('shows a reason it does not know as the server words it', () => {
    const t = { ...base, state: 'deferred' as const, deferred: 'tide', deferredDetail: 'low tide' };
    expect(tieringSummary(t).detail).toBe('low tide');
    expect(tieringSummary({ ...base, state: 'blocked', blocker: 'tide' }).detail).toBe('tide');
  });

  it('describes the last transfer', () => {
    expect(lastTransfer(base)).toBeNull();
    expect(lastTransfer({ ...base, last })).toBe('last transfer moved 1 range (2.0 KiB) in 2.00 s');
    expect(
      lastTransfer({ ...base, last: { ...last, outcome: 'failed', error: 'internal error' } }),
    ).toBe('last transfer failed after 1 range (2.0 KiB): internal error');
    expect(lastTransfer({ ...base, last: { ...last, outcome: 'superseded' } })).toBe(
      'last transfer moved 1 range (2.0 KiB) before the index or the dataset’s role changed',
    );
  });
});
