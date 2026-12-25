import { describe, expect, it } from 'vitest';
import type { Hierarchy, TreeNode } from './browse';
import { filteredTree, LevelTree } from './level-tree.svelte';

const node = (iri: string, children = 0): TreeNode => ({
  iri,
  label: iri.toUpperCase(),
  labelLang: null,
  shortForm: null,
  kinds: ['class'],
  deprecated: false,
  children,
  parents: 0,
});

const answer = (h: Partial<Hierarchy>): Hierarchy => ({
  dataset: 'd',
  commit: 1,
  kind: 'class',
  node: null,
  children: [],
  total: h.children?.length ?? 0,
  offset: 0,
  limit: 1000,
  next: null,
  order: 'label',
  ...h,
});

// a: b, c; b: d
const KIDS: Record<string, TreeNode[]> = {
  '': [node('a', 2)],
  a: [node('b', 1), node('c')],
  b: [node('d')],
};
const PARENTS: Record<string, string> = { b: 'a', c: 'a', d: 'b' };

function reader(log: string[]) {
  return async (q: { iri?: string; ancestors?: boolean }) => {
    log.push(`${q.iri ?? ''}${q.ancestors ? '^' : ''}`);
    if (q.ancestors) {
      const edges: [string, string][] = [];
      const nodes: TreeNode[] = [];
      for (let n = q.iri!; PARENTS[n]; n = PARENTS[n]) {
        edges.push([n, PARENTS[n]]);
        nodes.push(node(PARENTS[n], 1));
      }
      return answer({ node: node(q.iri!), ancestors: { nodes, edges, truncated: false } });
    }
    return answer({ node: q.iri ? node(q.iri) : null, children: KIDS[q.iri ?? ''] ?? [] });
  };
}

describe('LevelTree', () => {
  it('reads the roots, then a level once when its node opens', async () => {
    const log: string[] = [];
    const names: string[] = [];
    const t = new LevelTree(reader(log), (ns) => names.push(...ns.map((n) => n.iri)));
    await t.load(null);
    expect(t.roots()).toEqual(['a']);
    expect(t.more('a')).toBe(true);
    await Promise.all([t.load('a'), t.load('a')]);
    expect(t.children('a')).toEqual(['b', 'c']);
    expect(t.more('a')).toBe(false);
    expect(t.more('c')).toBe(false);
    expect(log).toEqual(['', 'a']);
    expect(names).toContain('b');
  });

  it('reveals the path to a deep node and answers the ancestors to open', async () => {
    const log: string[] = [];
    const t = new LevelTree(reader(log));
    const anc = await t.reveal('d');
    expect(new Set(anc)).toEqual(new Set(['a', 'b']));
    expect(t.children('a')).toEqual(['b', 'c']);
    expect(t.children('b')).toEqual(['d']);
  });

  it('reads further pages of a long level until the selection shows in it', async () => {
    // root r has 2,500 children c0..c2499 in pages of 1,000, and c2200 is the selection
    const kids = Array.from({ length: 2500 }, (_, i) => `c${i}`);
    const reader = async (q: { iri?: string; ancestors?: boolean; offset?: number }) => {
      if (q.ancestors)
        return answer({
          node: node('c2200'),
          ancestors: { nodes: [node('r', 2500)], edges: [['c2200', 'r']], truncated: false },
        });
      if (q.iri === 'r') {
        const at = q.offset ?? 0;
        const page = kids.slice(at, at + 1000);
        return answer({
          node: node('r', 2500),
          children: page.map((k) => node(k)),
          total: 2500,
          offset: at,
        });
      }
      return answer({ children: [node('r', 2500)] });
    };
    const t = new LevelTree(reader);
    const anc = await t.reveal('c2200');
    expect(anc).toEqual(['r']);
    expect(t.children('r')).toContain('c2200');
    expect(t.children('r')).toHaveLength(2500);
    expect(t.clippedOf('r')).toBeNull();
  });

  it('forgets its levels on reset and reads the open ones again', async () => {
    const log: string[] = [];
    const t = new LevelTree(reader(log));
    await t.load(null);
    await t.load('a');
    t.reset(['a']);
    expect(t.roots()).toEqual([]);
    await t.load(null);
    await t.load('a');
    expect(t.children('a')).toEqual(['b', 'c']);
    expect(log).toEqual(['', 'a', '', 'a']);
  });
});

describe('filteredTree', () => {
  it('joins the hits and their ancestors into one tree', () => {
    const tree = filteredTree([
      answer({
        node: node('d'),
        ancestors: {
          nodes: [node('b'), node('a')],
          edges: [
            ['d', 'b'],
            ['b', 'a'],
          ],
          truncated: false,
        },
      }),
      answer({
        node: node('c'),
        ancestors: { nodes: [node('a')], edges: [['c', 'a']], truncated: false },
      }),
    ]);
    expect(tree.roots).toEqual(['a']);
    expect(tree.children.get('a')?.sort()).toEqual(['b', 'c']);
    expect(tree.children.get('b')).toEqual(['d']);
  });
});

describe('a clipped level', () => {
  it('reads the rest a page at a time', async () => {
    const all = Array.from({ length: 25 }, (_, i) => `urn:c${String(i).padStart(2, '0')}`);
    const node = (iri: string) =>
      ({
        iri,
        label: iri,
        labelLang: null,
        shortForm: null,
        kinds: ['class'],
        deprecated: false,
        children: 0,
        parents: 1,
      }) as never;
    const t = new LevelTree(async (q) => {
      const off = q.offset ?? 0;
      const page = q.iri ? all.slice(off, off + 10) : ['urn:p'];
      return {
        dataset: 'd',
        commit: 1,
        kind: 'class',
        node: null,
        children: page.map(node),
        total: q.iri ? all.length : 1,
        offset: off,
        limit: 10,
        next: null,
        order: 'label',
      };
    });
    await t.load('urn:p');
    expect(t.clippedOf('urn:p')).toEqual({ shown: 10, total: 25 });
    await t.loadMore('urn:p');
    await t.loadMore('urn:p');
    expect(t.children('urn:p')).toEqual(all);
    expect(t.clippedOf('urn:p')).toBeNull();
  });
});

describe('LevelTree.drop', () => {
  it('forgets the levels, reads nothing and drops an answer still on its way', async () => {
    let release: (h: Hierarchy) => void = () => {};
    const names: string[][] = [];
    const t = new LevelTree(
      () => new Promise<Hierarchy>((r) => (release = r)),
      (nodes) => names.push(nodes.map((n) => n.iri)),
    );
    t.reset();
    expect(t.loading).toBe(true);
    t.drop();
    expect(t.loading).toBe(false);
    release(answer({ children: [node('a')] }));
    await new Promise((r) => setTimeout(r, 0));
    expect(t.roots()).toEqual([]);
    expect(names).toEqual([]);
  });
});

describe('a level that cannot be read', () => {
  /** A tree whose reads fail while `down.on` is set, with one clipped child level. */
  function flaky() {
    const down = { on: false };
    const t = new LevelTree(async (q) => {
      if (down.on) throw new Error('offline');
      if (!q.iri) return answer({ children: [node('a', 3)] });
      return q.offset
        ? answer({ children: [node('c')], total: 2, offset: 1 })
        : answer({ children: [node('b')], total: 2 });
    });
    return { t, down };
  }

  it('keeps the reason under its parent and reads it again', async () => {
    const { t, down } = flaky();
    await t.load(null);
    down.on = true;
    await t.load('a');
    expect(t.failed('a')).toBe('offline');
    expect(t.error).toBeNull();
    expect(t.more('a')).toBe(true);
    down.on = false;
    await t.next('a');
    expect(t.failed('a')).toBeNull();
    expect(t.children('a')).toEqual(['b']);
  });

  it('keeps the reason of a failed next page, rejects, and reads the page again', async () => {
    const { t, down } = flaky();
    await t.load(null);
    await t.load('a');
    down.on = true;
    await expect(t.next('a')).rejects.toThrow('offline');
    expect(t.failed('a')).toBe('offline');
    expect(t.children('a')).toEqual(['b']);
    down.on = false;
    await t.next('a');
    expect(t.failed('a')).toBeNull();
    expect(t.children('a')).toEqual(['b', 'c']);
  });

  it('forgets the reasons with the levels, and a late failure of a dropped read', async () => {
    let fail: (e: Error) => void = () => {};
    const t = new LevelTree(() => new Promise<Hierarchy>((_, r) => (fail = r)));
    const old = t.load('a');
    t.drop();
    fail(new Error('late'));
    await old;
    expect(t.failed('a')).toBeNull();
  });
});
