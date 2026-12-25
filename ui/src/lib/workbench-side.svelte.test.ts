import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import * as api from './api';
import WorkbenchSideErrors from './components/WorkbenchSideErrors.svelte';
import { WorkbenchSide } from './workbench-side.svelte';

afterEach(() => vi.restoreAllMocks());

const rows = (...graphs: string[]) =>
  graphs.map((value) => ({ g: { type: 'uri' as const, value } }));
const list = (...names: string[]) =>
  ({ branches: names.map((name) => ({ name, protected: true })) }) as unknown as api.BranchList;
const names = (s: WorkbenchSide) => s.branches.map((b) => b.name);

describe('WorkbenchSide', () => {
  it('drops the late answers and failures of the dataset before', async () => {
    const graphs = Promise.withResolvers<ReturnType<typeof rows>>();
    const branches = Promise.withResolvers<api.BranchList>();
    const signals: (AbortSignal | undefined)[] = [];
    vi.spyOn(api, 'select').mockImplementation((ds) =>
      ds === 'a' ? graphs.promise : Promise.resolve(rows('urn:b')),
    );
    vi.spyOn(api, 'branches').mockImplementation((ds, signal) => {
      signals.push(signal);
      return ds === 'a' ? branches.promise : Promise.resolve(list('b-main'));
    });
    const s = new WorkbenchSide('Q');
    const first = s.load('a', null);
    await s.load('b', null);
    expect(signals[0]?.aborted).toBe(true);
    graphs.reject(new Error('late'));
    branches.resolve(list('a-main'));
    await first;
    expect(s.graphs).toEqual(['urn:b']);
    expect(names(s)).toEqual(['b-main']);
    expect(s.graphsError).toBeNull();
  });

  it('reports a failed list, reads the other, and clears the error on a retry', async () => {
    vi.spyOn(api, 'select').mockResolvedValue(rows('urn:g', 'urn:skip'));
    const branches = vi
      .spyOn(api, 'branches')
      .mockRejectedValueOnce(new api.ApiError(500, 'offline'))
      .mockResolvedValueOnce(list('main'))
      .mockRejectedValueOnce(new api.ApiError(503, 'busy'));
    const s = new WorkbenchSide('Q', (g) => g !== 'urn:skip');
    await s.load('a', null);
    expect(s.graphs).toEqual(['urn:g']);
    expect(s.branchesError).toContain('offline');
    await s.load('a', null);
    expect(s.branchesError).toBeNull();
    expect(names(s)).toEqual(['main']);
    // a later failure keeps the protection the same dataset showed
    await s.load('a', 'dev');
    expect(s.branchesError).toContain('busy');
    expect(names(s)).toEqual(['main']);
    // and another dataset starts without it
    branches.mockRejectedValueOnce(new api.ApiError(500, 'offline'));
    await s.load('b', null);
    expect(names(s)).toEqual([]);
  });

  it('takes a missing route as a server without branches', async () => {
    vi.spyOn(api, 'select').mockResolvedValue([]);
    vi.spyOn(api, 'branches').mockRejectedValue(new api.ApiError(404, 'no route'));
    const s = new WorkbenchSide('Q');
    await s.load('a', null);
    expect(s.branchesError).toBeNull();
  });
});

describe('WorkbenchSideErrors', () => {
  const props = { graphsError: null, branchesError: null, branch: null, onretry: () => {} };
  it('says that protection is unknown when the branches were not read', () => {
    expect(render(WorkbenchSideErrors, { props }).body).not.toContain('role="alert"');
    const body = render(WorkbenchSideErrors, {
      props: { ...props, branchesError: 'offline' },
    }).body;
    expect(body).toContain('role="alert"');
    expect(body).toContain('cannot tell whether main is protected');
    expect(body).toContain('Retry');
    expect(body).not.toContain('vocabulary graphs');
  });
});

describe('routeMissing', () => {
  it('is only the statuses of a server without the route', () => {
    for (const s of [404, 405, 501]) expect(api.routeMissing(new api.ApiError(s, ''))).toBe(true);
    for (const s of [0, 401, 403, 500, 503])
      expect(api.routeMissing(new api.ApiError(s, ''))).toBe(false);
    expect(api.routeMissing(new Error('x'))).toBe(false);
  });
});
