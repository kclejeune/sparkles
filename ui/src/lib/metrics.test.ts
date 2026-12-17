import { describe, it, expect } from 'vitest';
import { requestRows } from './metrics';
import type { MetricsSnapshot } from './api';

function snapshot(count: number, uptimeSeconds = 20, bound = 1) {
  return {
    uptimeSeconds,
    bucketBounds: [bound],
    requests: [
      {
        dataset: 'org',
        operation: 'query',
        outcomes: { ok: count },
        count,
        buckets: [count, count],
      },
    ],
  } as MetricsSnapshot;
}

describe('latency windows', () => {
  it('uses elapsed time only for comparable samples with traffic', () => {
    expect(requestRows(snapshot(9), snapshot(5), 8)[0]).toMatchObject({
      rate: 0.5,
      windowed: true,
    });
    expect(requestRows(snapshot(9), snapshot(9), 8)[0]).toMatchObject({ rate: 0, windowed: false });
  });
  it.each([null, snapshot(12), snapshot(1, 60), snapshot(2, 10, 2)])(
    'does not claim an interval after a reset or before a baseline',
    (prev) => {
      expect(requestRows(snapshot(9), prev, 8)[0]).toMatchObject({
        rate: null,
        windowed: false,
        p50: 0.5,
      });
    },
  );
});
