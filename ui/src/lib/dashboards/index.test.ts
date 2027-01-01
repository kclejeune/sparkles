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
  pinned,
  viewTarget,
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
it('binds ?__commit to the state that the target reads', () => {
  const shared = bindings({ from: 'now-1h', to: 'now', at: 'commit:3' }, [], {});
  const target = panelFor({ kind: 'sparql', query: 'ASK {}', refId: 'A' }).targets[0];
  const own = pinned({ ...target, at: 'commit:7' }, 'commit:3', shared);
  expect(own.at).toBe('commit:7');
  expect(own.bindings.values.__commit).toBe('commit:7');
  const global = pinned(target, 'commit:3', shared);
  expect(global.at).toBe('commit:3');
  expect(global.bindings.values.__commit).toBe('commit:3');
  expect(global.bindings.parameters.__commit).toEqual({ type: 'string' });
  const head = pinned(target, undefined, shared);
  expect(head.at).toBeUndefined();
  expect(head.bindings.values).not.toHaveProperty('__commit');
  expect(shared.values).not.toHaveProperty('__commit');
});
it('reads a view in place of a query only where the rows stay the same', () => {
  const query = 'SELECT ?team WHERE { ?team a <urn:Team> }';
  const target = { kind: 'sparql', query, refId: 'B', at: 'commit:7', dataset: 'hr' } as const;
  const view = { name: 'teams', definition: { query, branches: ['main', 'release/*'] } };
  expect(viewTarget(target, view, 'main', ['team2']).target).toEqual({
    kind: 'view',
    name: 'teams',
    refId: 'B',
    at: 'commit:7',
    dataset: 'hr',
  });
  expect(viewTarget(target, view, 'release/1').target).toBeDefined();
  expect(viewTarget(target, view, 'dev').reason).toContain('dev');
  expect(viewTarget(target, view, 'main', ['team']).reason).toContain('?team');
  const windowed = { ...target, query: query + ' FILTER(?t > $__from)' };
  const same = { ...view, definition: { ...view.definition, query: windowed.query } };
  expect(viewTarget(windowed, same, 'main').reason).toContain('?__from');
  expect(viewTarget({ ...target, query: query + ' LIMIT 1' }, view, 'main').reason).toBeDefined();
});
it('keeps a pinned CONSTRUCT query instead of a graph view that is filled later', () => {
  const query = 'CONSTRUCT { ?s a <urn:Team> } WHERE { ?s <urn:leads> ?o }';
  const target = { kind: 'sparql', query, refId: 'A' } as const;
  const graph = { name: 'teams', definition: { query, mode: 'graph' } } as const;
  const table = { name: 'teams', definition: { query, mode: 'table' } } as const;
  const own = { ...target, at: 'commit:7' };
  expect(viewTarget(own, graph, 'main').reason).toContain('pinned to commit:7');
  expect(viewTarget(own, graph, 'main', [], 'commit:3').reason).toContain('pinned to commit:7');
  expect(viewTarget(target, graph, 'main', [], 'commit:3').reason).toContain('pinned to commit:3');
  for (const at of [undefined, ''])
    expect(viewTarget(target, graph, 'main', [], at).target).toEqual({
      kind: 'view',
      name: 'teams',
      refId: 'A',
    });
  // a table view answers from the pinned state
  expect(viewTarget(own, table, 'main', [], 'commit:3').target).toMatchObject({ at: 'commit:7' });
});
