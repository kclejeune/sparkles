// A hierarchy read one level at a time from `GET /$/ontology/{ds}/hierarchy` (ROADMAP item
// 607): the ontology editor's class and property trees. A level is read when its node opens,
// the path to a selected entity is read from the route's ancestors, and a filter reads the
// entity search's hits with their ancestors as a tree of its own.

import { buildTree, type Tree } from './ontology';
import type { Hierarchy, TreeNode } from './browse';
import { revealInTrees } from './virtual-tree';

/** The children of one level that the tree reads at most. */
export const LEVEL_LIMIT = 1000;
/** The pages of a long level that revealing a selection reads at most. */
export const REVEAL_PAGES = 50;

export type LevelReader = (q: {
  iri?: string;
  ancestors?: boolean;
  offset?: number;
}) => Promise<Hierarchy>;
type ReadControl = { signal?: AbortSignal; read?: LevelReader };

export class LevelTree {
  /** The children of each read level, by parent, with `''` for the roots. */
  levels = $state<Record<string, string[]>>({});
  /** The number of children of each node the tree has seen. */
  counts = $state<Record<string, number>>({});
  /** The levels that hold fewer children than the node has, past `LEVEL_LIMIT`. */
  clipped = $state<Record<string, number>>({});
  /** Whether the roots are being read. */
  loading = $state(false);
  error = $state<string | null>(null);
  /** Why the last read of a level failed, by parent, until a read of it succeeds. */
  errors = $state<Record<string, string>>({});
  #pending = new Map<string, { promise: Promise<void>; signal?: AbortSignal }>();
  #generation = 0;

  constructor(
    private read: LevelReader,
    /** Called with every node an answer names, for the page's labels. */
    private onnames: (nodes: TreeNode[]) => void = () => {},
  ) {}

  roots(): string[] {
    return this.levels[''] ?? [];
  }

  children(id: string): string[] {
    return this.levels[id] ?? [];
  }

  /** Whether `id` has children that the tree has not read. */
  more(id: string): boolean {
    return (this.counts[id] ?? 0) > 0 && !(id in this.levels);
  }

  /** Why the children of `id` (null: the roots), or their next page, could not be read. */
  failed(id: string | null): string | null {
    return this.errors[id ?? ''] ?? null;
  }

  #settle(key: string, failure: unknown = null) {
    if (failure != null)
      this.errors = { ...this.errors, [key]: (failure as Error).message ?? String(failure) };
    else if (key in this.errors) {
      const { [key]: _gone, ...rest } = this.errors;
      this.errors = rest;
    }
  }

  /**
   * Forget every level and drop the reads in flight, without reading again, for a tree the
   * person is not looking at when its dataset or graph changes. The next `reset` reads.
   */
  drop() {
    this.#generation++;
    this.#pending.clear();
    this.levels = {};
    this.counts = {};
    this.clipped = {};
    this.errors = {};
    this.loading = false;
    this.error = null;
  }

  /** Forget every level, for a new commit or graph, and read the roots and `open` again. */
  reset(open: Iterable<string> = []) {
    this.#generation++;
    this.#pending.clear();
    this.levels = {};
    this.counts = {};
    this.clipped = {};
    this.errors = {};
    void this.load(null);
    for (const id of open) void this.load(id);
  }

  #take(nodes: TreeNode[]) {
    if (!nodes.length) return;
    const counts = { ...this.counts };
    for (const n of nodes) counts[n.iri] = n.children;
    this.counts = counts;
    this.onnames(nodes);
  }

  /** How many children of `id` (null: the roots) the tree shows and holds, when it holds more. */
  clippedOf(id: string | null): { shown: number; total: number } | null {
    const key = id ?? '';
    const total = this.clipped[key];
    return total ? { shown: this.levels[key]?.length ?? 0, total } : null;
  }

  /** Read what is missing of a level: the level itself after a failed read, or its next page. */
  next(id: string | null): Promise<void> {
    return (id ?? '') in this.levels ? this.loadMore(id) : this.load(id);
  }

  /**
   * Read the next page of a clipped level and add it to the level's children. It rejects when
   * the read fails, and `failed` keeps the reason for the tree.
   */
  loadMore(id: string | null, control: ReadControl = {}): Promise<void> {
    if (control.signal?.aborted) return Promise.resolve();
    const key = id ?? '';
    const have = this.levels[key];
    if (!have || !this.clipped[key]) return Promise.resolve();
    const pk = `more:${key}`;
    const was = this.#pending.get(pk);
    if (was && !was.signal?.aborted) return was.promise;
    const gen = this.#generation;
    const p = (control.read ?? this.read)({ ...(id ? { iri: id } : {}), offset: have.length })
      .then((h) => {
        if (gen !== this.#generation || control.signal?.aborted) return;
        this.#take(h.children);
        const seen = new Set(have);
        const next = [...have, ...h.children.map((c) => c.iri).filter((i) => !seen.has(i))];
        this.levels = { ...this.levels, [key]: next };
        const clipped = { ...this.clipped };
        if (next.length >= h.total || !h.children.length) delete clipped[key];
        else clipped[key] = h.total;
        this.clipped = clipped;
        this.#settle(key);
      })
      .catch((e: unknown) => {
        if (gen === this.#generation && !control.signal?.aborted) this.#settle(key, e);
        throw e;
      })
      .finally(() => {
        if (this.#pending.get(pk)?.promise === p) this.#pending.delete(pk);
      });
    this.#pending.set(pk, { promise: p, signal: control.signal });
    return p;
  }

  /** Read the children of `id`, or the roots for null, once. */
  load(id: string | null, control: ReadControl = {}): Promise<void> {
    if (control.signal?.aborted) return Promise.resolve();
    const key = id ?? '';
    if (key in this.levels) return Promise.resolve();
    const was = this.#pending.get(key);
    if (was && !was.signal?.aborted) return was.promise;
    const gen = this.#generation;
    if (!id) this.loading = true;
    const p = (control.read ?? this.read)(id ? { iri: id } : {})
      .then((h) => {
        if (gen !== this.#generation || control.signal?.aborted) return;
        this.#take([...(h.node ? [h.node] : []), ...h.children]);
        this.levels = { ...this.levels, [key]: h.children.map((c) => c.iri) };
        if (h.total > h.children.length) this.clipped = { ...this.clipped, [key]: h.total };
        if (!id) this.error = null;
        this.#settle(key);
      })
      .catch((e: unknown) => {
        if (gen !== this.#generation || control.signal?.aborted) return;
        this.#settle(key, e);
        if (!id) this.error = this.failed(null);
      })
      .finally(() => {
        if (this.#pending.get(key)?.promise === p) {
          this.#pending.delete(key);
          if (!id && gen === this.#generation) this.loading = false;
        }
      });
    this.#pending.set(key, { promise: p, signal: control.signal });
    return p;
  }

  /**
   * Read the path from a root to `iri`: its ancestors from the route, and the level of each
   * so the path shows in place. Answers the ancestors to open, nearest last.
   */
  async reveal(iri: string, control: ReadControl & { answer?: Hierarchy } = {}): Promise<string[]> {
    const gen = this.#generation;
    const active = () => gen === this.#generation && !control.signal?.aborted;
    if (!active()) return [];
    const h = control.answer ?? (await (control.read ?? this.read)({ iri, ancestors: true }));
    if (!active()) return [];
    const anc = h.ancestors;
    if (!anc) return [];
    this.#take(anc.nodes);
    const ids = new Set<string>();
    const parents = new Map<string, string[]>();
    for (const [c, p] of anc.edges) parents.set(c, [...(parents.get(c) ?? []), p]);
    const walk = (n: string) => {
      for (const p of parents.get(n) ?? []) if (!ids.has(p)) (ids.add(p), walk(p));
    };
    walk(iri);
    // Roots belong to the source view. Selection-owned path reads have their own
    // controls so an obsolete error cannot invalidate a newer reveal.
    await Promise.all([null, ...ids].map((a) => this.load(a, a == null ? {} : control)));
    if (!active()) return [];
    // a level past its first page may not hold the path's next node yet, so read further
    // pages until it does, or the selection would never show in its tree
    const path = new Set([iri, ...ids]);
    const want: [string | null, string][] = [];
    for (const n of path) {
      const ps = parents.get(n) ?? [];
      if (ps.length) for (const p of ps) want.push([p, n]);
      else want.push([null, n]);
    }
    await Promise.all(want.map(([p, n]) => this.#reach(p, n, gen, control)));
    return active() ? [...ids] : [];
  }

  /** Read pages of the clipped level of `parent` until it holds `child`, up to a bound. */
  async #reach(parent: string | null, child: string, gen: number, control: ReadControl) {
    const key = parent ?? '';
    for (let i = 0; i < REVEAL_PAGES; i++) {
      if (gen !== this.#generation || control.signal?.aborted) return;
      const have = this.levels[key];
      if (!have || have.includes(child) || !this.clipped[key]) return;
      await this.loadMore(parent, control);
    }
  }
}

/**
 * The tree a filter shows: `hits` and their ancestors from the route, joined by the
 * route's child–parent edges. Each hit's reader answer carries its ancestors.
 */
export function filteredTree(answers: Hierarchy[]): Tree {
  const nodes = new Set<string>();
  const edges: [string, string][] = [];
  for (const h of answers) {
    if (h.node) nodes.add(h.node.iri);
    for (const n of h.ancestors?.nodes ?? []) nodes.add(n.iri);
    for (const e of h.ancestors?.edges ?? []) edges.push(e);
  }
  return buildTree(nodes, edges);
}

/**
 * Scrolls the row of `iri` in a tree into view once the tree lists it, so a selection that
 * arrives by link shows in its tree as well as in the detail panel. The trees draw only the
 * rows in view, so the row is found in the trees' own rows and not in the page.
 */
export function scrollToRow(iri: string, tries = 10) {
  if (typeof document === 'undefined') return;
  if (!revealInTrees(iri) && tries > 0) requestAnimationFrame(() => scrollToRow(iri, tries - 1));
}
