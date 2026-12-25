import { describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import { ApiError, type Task } from './api';
import type { AlgoRows } from './algo';
import CommunityControls from './components/CommunityControls.svelte';
import { CommunityState, type CommunityDeps } from './embedding-communities.svelte';

const prefixes = { ex: 'http://ex/' };
const rows = (values: Record<string, string>): AlgoRows => ({
  values: new Map(Object.entries(values)),
  sizes: new Map([['1', 40]]),
  levels: [0],
  summary: { modularity: 0.41, communities: 3 },
});
const target = (entities = ['http://ex/a', '_:b0', 'http://ex/c'], commit = 7) => ({
  ds: 'org@main',
  commit,
  entities,
  prefixes,
});

function setup(deps: Partial<CommunityDeps> = {}) {
  const d = {
    projections: vi.fn(async () => ['social']),
    run: vi.fn<CommunityDeps['run']>(async () => rows({ 'http://ex/a': '1' })),
    cancel: vi.fn(async () => true),
    ...deps,
  };
  return { s: new CommunityState(d), d };
}

describe('the settings of a Leiden colouring', () => {
  it('name every relation, typed predicates or a stored projection', () => {
    const { s } = setup();
    expect(s.projection(prefixes)).toEqual({ all: true });
    s.relations = 'stored:social';
    expect(s.projection(prefixes)).toEqual({ name: 'social' });
    s.relations = 'predicates';
    expect(s.projection(prefixes)).toHaveProperty('problem');
    s.predicates = 'ex:knows, <http://ex/worksFor> ex:knows';
    expect(s.projection(prefixes)).toEqual({
      predicates: ['http://ex/knows', 'http://ex/worksFor'],
    });
    s.predicates = 'nope:knows"';
    expect(s.projection(prefixes)).toHaveProperty('problem');
  });

  it('survive an address, which leaves the defaults out', () => {
    const { s } = setup();
    const p = new URLSearchParams();
    s.save(p);
    expect(p.toString()).toBe('');
    s.relations = 'predicates';
    s.predicates = ' ex:knows ';
    s.resolution = 0.5;
    s.seed = 0;
    s.save(p);
    const t = setup().s;
    t.restore(p);
    expect([t.relations, t.predicates, t.resolution, t.seed]).toEqual([
      'predicates',
      'ex:knows',
      0.5,
      0,
    ]);
  });

  it('ignore an address that holds no valid setting', () => {
    const { s } = setup();
    s.restore(new URLSearchParams('relations=stored:&resolution=-1&seed=1.5'));
    expect([s.relations, s.resolution, s.seed]).toEqual(['all', 1, 42]);
  });
});

describe('a Leiden colouring', () => {
  it('reads the drawn IRIs at the commit of the map', async () => {
    const { s, d } = setup();
    s.resolution = 2;
    await s.run(target());
    const [ctx, spec, projection, iris, params] = vi.mocked(d.run).mock.calls[0];
    expect(ctx).toMatchObject({ ds: 'org@main', at: 'commit:7' });
    expect(spec.id).toBe('leiden');
    expect(projection).toEqual({ all: true });
    expect(iris).toEqual(['http://ex/a', 'http://ex/c']);
    expect(params).toEqual({ resolution: 2, seed: 42 });
    expect(s.running).toBe(false);
    expect(s.communities?.of.get('http://ex/a')).toBe('1');
    expect(s.summary).toContain('modularity 0.41');
  });

  it('does not run with settings the server would refuse', async () => {
    const { s, d } = setup();
    s.seed = 1.5;
    await s.run(target());
    expect(s.error).toContain('seed');
    s.seed = 1;
    s.relations = 'predicates';
    await s.run(target());
    expect(s.error).toContain('predicates');
    expect(d.run).not.toHaveBeenCalled();
    expect(s.running).toBe(false);
  });

  it('keeps the newest run when an older one ends last', async () => {
    const ends: ((r: AlgoRows) => void)[] = [];
    const { s, d } = setup({ run: vi.fn(() => new Promise<AlgoRows>((r) => ends.push(r))) });
    const first = s.run(target());
    const second = s.run(target(['http://ex/z'], 8));
    expect(vi.mocked(d.run).mock.calls[0][0].signal?.aborted).toBe(true);
    ends[1](rows({ 'http://ex/z': '2' }));
    await second;
    ends[0](rows({ 'http://ex/a': '1' }));
    await first;
    expect([...s.communities!.of.keys()]).toEqual(['http://ex/z']);
  });

  it('follows and cancels its task', async () => {
    let end = (_: Error) => {};
    const { s, d } = setup({
      run: vi.fn<CommunityDeps['run']>((ctx) => {
        ctx.onTask?.({ id: 't1', state: 'running' } as Task);
        return new Promise((_, reject) => (end = reject));
      }),
    });
    expect(await s.cancel()).toBe(false);
    const run = s.run(target());
    expect(s.task?.id).toBe('t1');
    expect(await s.cancel()).toBe(true);
    expect(d.cancel).toHaveBeenCalledWith('t1');
    end(new Error('The run was cancelled.'));
    await run;
    expect(s.task).toBeNull();
    expect(s.error).toContain('cancelled');
  });

  it('drops the old communities when a run fails', async () => {
    const { s, d } = setup();
    await s.run(target());
    vi.mocked(d.run).mockRejectedValueOnce(new ApiError(403, 'read access required'));
    await s.run(target());
    expect(s.communities).toBeNull();
    expect(s.error).toContain('read access required');
  });

  it('forgets the results and the projections of another dataset', async () => {
    const { s } = setup();
    await s.open('org');
    await s.run(target());
    expect(s.stored).toEqual(['social']);
    const opening = s.open('other');
    expect(s.stored).toEqual([]);
    expect(s.communities).toBeNull();
    await opening;
    expect(s.stored).toEqual(['social']);
  });
});

describe('the controls', () => {
  const html = (s: CommunityState) =>
    render(CommunityControls, { props: { state: s, onrun: () => {} } }).body;

  it('offer the stored projections and keep one the address names', async () => {
    const { s } = setup();
    await s.open('org');
    s.relations = 'stored:gone';
    const body = html(s);
    expect(body).toContain('stored:social');
    expect(body).toContain('stored:gone');
    expect(body).not.toContain('Community predicates');
  });

  it('ask for predicates and show the state of the run', async () => {
    const { s } = setup();
    s.relations = 'predicates';
    await s.run(target());
    const body = html(s);
    expect(body).toContain('Community predicates');
    expect(body).toContain('role="alert"');
    s.relations = 'all';
    await s.run(target());
    expect(html(s)).toContain('modularity 0.41');
  });
});
