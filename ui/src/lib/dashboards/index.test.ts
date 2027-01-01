import { expect, it } from 'vitest';
import {
  bindings,
  instant,
  transform,
  infer,
  pin,
  takePin,
  panelFor,
  frame,
  type Frame,
} from './index';
it('resolves both bounds from one clock and preserves typed selections', () => {
  const now = Date.UTC(2026, 0, 3, 5);
  const b = bindings(
    { from: 'now-15m', to: 'now' },
    [{ name: 'team', type: 'string', multi: true }],
    { team: 'red,blue' },
    now,
  );
  expect(b.values).toMatchObject({
    __from: '2026-01-03T04:45:00.000Z',
    __to: '2026-01-03T05:00:00.000Z',
    team: ['red', 'blue'],
  });
  expect(b.parameters.team).toMatchObject({ type: 'string', list: true });
  expect(instant('now/d', now)).toBe(Date.UTC(2026, 0, 3));
  expect(() => bindings({ from: 'now', to: 'now-1h' }, [], {})).toThrow();
});
it('keeps bounded transforms independent from their source and handles zero divisors', () => {
  const data: Frame = {
    cols: ['a', 'b'],
    rows: [
      [
        { type: 'literal', value: '1' },
        { type: 'literal', value: '0' },
      ],
    ],
  };
  const result = transform(data, [
    { kind: 'calculateField', left: 'a', right: 'b', operator: '/', alias: 'ratio' },
  ]);
  expect(result.rows[0][2]).toBeNull();
  expect(data.cols).toHaveLength(2);
  expect(infer(transform(data, [{ kind: 'filterFields', fields: ['a'] }]))).toBe('stat');
});

it('discards pending pins on sign-out and limits them to the chosen destination', () => {
  const tenure = new AbortController();
  const panel = panelFor({ kind: 'view', name: 'totals', refId: 'A' });
  pin(panel, 'metrics', 'weekly', tenure.signal);
  expect(takePin('other', 'weekly')).toBeUndefined();
  pin(panel, 'metrics', 'weekly', tenure.signal);
  expect(takePin('metrics', 'weekly')).toBe(panel);
  expect(takePin('metrics', 'weekly')).toBeUndefined();
  pin(panel, 'metrics', 'weekly', tenure.signal);
  tenure.abort();
  expect(takePin('metrics', 'weekly')).toBeUndefined();
});
it('keeps false ASK results and empty tables distinct', () => {
  const answer = frame({ boolean: false });
  expect(answer.rows[0][0]?.value).toBe('false');
  expect(infer({ cols: ['x'], rows: [] })).toBe('table');
});
