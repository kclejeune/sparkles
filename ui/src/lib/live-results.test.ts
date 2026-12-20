import { expect, it } from 'vitest';
import { LiveResults } from './live-results';

const row = (value: string) => ({ values: [{ type: 'uri' as const, value }] });
it('publishes snapshot pages together and combines multiset deltas', () => {
  const live = new LiveResults();
  expect(
    live.apply({
      id: 'a',
      event: 'snapshot',
      data: { commit: 1, vars: ['x'], rows: [{ ...row('a'), count: 4 }], more: true },
    }),
  ).toBeNull();
  expect(
    live.apply({ id: 'a', event: 'snapshot', data: { commit: 1, vars: ['x'], rows: [row('b')] } })
      ?.size,
  ).toBe(2);
  expect(
    live.apply({
      id: 'a',
      event: 'diff',
      data: { from: 1, commit: 2, removed: [row('a'), row('b')] },
    })?.sample,
  ).toEqual([{ ...row('a'), count: 3 }]);
  expect(() => live.apply({ id: 'a', event: 'diff', data: { from: 1, commit: 3 } })).toThrow(
    'out of sync',
  );
});
it('uses old positions for removals and new positions for additions, then resets', () => {
  const live = new LiveResults();
  live.apply({
    id: 'a',
    event: 'snapshot',
    data: { commit: 1, rows: ['a', 'b', 'c'].map((v, position) => ({ ...row(v), position })) },
  });
  const updated = live.apply({
    id: 'a',
    event: 'diff',
    data: {
      from: 1,
      commit: 4,
      removed: [{ ...row('a'), position: 0 }],
      added: [{ ...row('d'), position: 1 }],
    },
  });
  expect(updated?.sample.map((r) => r.values)).toEqual(['b', 'd', 'c'].map((v) => row(v).values));
  expect(live.apply({ id: 'a', event: 'reset', data: { commit: 6, value: false } })).toMatchObject({
    value: false,
    size: 0,
  });
});
