import { afterEach, expect, it, vi } from 'vitest';
import { runDashboardTarget, type DashboardTarget } from './dashboards';

afterEach(() => vi.unstubAllGlobals());

it.each([
  ['commit:7', 'commit:3', 'commit:7'],
  ['commit:7', undefined, 'commit:7'],
  [undefined, 'commit:3', 'commit:3'],
  [undefined, undefined, undefined],
])('reads and binds one state for target pin %s and dashboard pin %s', async (own, at, state) => {
  const fetch = vi.fn(async (_url: string, _init: RequestInit) =>
    Response.json({ queryType: 'SELECT', vars: [], rows: [], meta: {} }),
  );
  vi.stubGlobal('fetch', fetch);
  const target: DashboardTarget = { kind: 'sparql', query: 'ASK {}', refId: 'A', at: own };
  const bindings = { values: { team: 'red' }, parameters: { team: { type: 'string' } } };
  const signal = new AbortController().signal;
  await runDashboardTarget('ds', 'main', target, bindings, undefined, at, signal);
  const [url, init] = fetch.mock.calls[0];
  expect(new URL(url, 'http://localhost').searchParams.get('at')).toBe(state ?? null);
  const body = JSON.parse(String(init.body));
  expect(body.values).toEqual({ team: 'red', ...(state && { __commit: state }) });
  expect('__commit' in body.parameters).toBe(!!state);
});
