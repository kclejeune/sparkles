// Why is this inferred? (docs/specs/U10-canvas-lenses.md §2.4): the derivation trees of
// `POST /$/reason/{ds}/explain` (docs/API.md#explanations), and what the panel and the
// canvas need from them. No Svelte here.

import * as api from './api';
import type { Term } from './api';
import { termKey } from './rdf';

export type WhyContext = { source: 'materialized' | 'demand'; profile?: string };

export type WhyTriple = { s: Term; p: Term; o: Term };

export type ReadContext = {
  commit: number;
  source: 'materialized' | 'rdfsOnRead' | 'demand';
  readAtHead?: boolean;
};

export type Derivation = {
  id: number;
  triple: WhyTriple;
  kind: 'asserted' | 'axiom' | 'derived' | 'ref' | 'unexplained';
  depth: number;
  graph?: string;
  rule?: { name: string; profile: string; owl2rl?: string };
  premises?: Derivation[];
  bindings?: Record<string, Term>;
  builtins?: { call: string; holds: true }[];
  generalized?: boolean;
  missing?: boolean;
  /** The original read of a materialized subtree inside a mixed tree. */
  read?: ReadContext;
  /** A repeat of the node with this id given earlier, without its premises. */
  shared?: boolean;
  /**
   * A fact of a relation that a rule program declares. Its `triple` holds the
   * relation's reserved IRI and is no fact of the data.
   */
  relation?: RelationAtom;
};

/** A relation fact of a rule program, `name(args)`. */
export type RelationAtom = { name: string; args: Term[] };

export type Explanation = {
  mode: 'why';
  entailed: true;
  commit: number;
  source: 'materialized' | 'rdfsOnRead' | 'demand';
  /** Optional SHA-256 identity of the materialization that produced this derivation. */
  sourceId?: string | null;
  partial?: boolean;
  reason?: string;
  trees: Derivation[];
  more: boolean;
  readAtHead?: boolean;
  stale?: boolean | null;
  commitsSince?: number;
  staleReason?: string;
};

/** What the panel shows: the trees, or why there are none. */
export type WhyResult =
  | { ok: true; explanation: Explanation }
  | { ok: false; kind: 'none' | 'budget' | 'unavailable' | 'error'; message: string };

/** The most derivations the panel asks for, whose top rules differ (§2.4). */
export const MAX_TREES = 5;

const NONE = 'No derivation found.';
const BUDGET = 'The derivation is deeper than the search limit.';

/** Ask why `triple` is entailed. A `404`, `422` or `501` is an answer, not an error. */
export async function explainTriple(
  ds: string,
  triple: WhyTriple,
  opts: Partial<WhyContext> & {
    maxTrees?: number;
    maxDepth?: number;
    signal?: AbortSignal;
  } = {},
): Promise<WhyResult> {
  try {
    const explanation = await api.json<Explanation>(
      `/api/v1/datasets/${encodeURIComponent(ds)}/reasoning/explain`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          triple,
          mode: 'why',
          maxTrees: opts.maxTrees ?? MAX_TREES,
          ...(opts.maxDepth ? { maxDepth: opts.maxDepth } : {}),
          source: opts.source,
          profile: opts.source === 'demand' ? opts.profile : undefined,
        }),
        signal: opts.signal,
      },
    );
    return { ok: true, explanation };
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    if (e instanceof api.ApiError) {
      if (e.status === 404 && e.code === 'no-visible-derivation')
        return { ok: false, kind: 'none', message: NONE };
      if (e.status === 422 && e.code === 'reasoning-budget')
        return { ok: false, kind: 'budget', message: BUDGET };
      if (e.status === 501 || (e.status === 404 && !e.code) || e.status === 405)
        return {
          ok: false,
          kind: 'unavailable',
          message: 'This server cannot explain inferences.',
        };
    }
    return { ok: false, kind: 'error', message: api.errorMessage(e) };
  }
}

/** The key of a triple, the same as an edge's `triple` gives. */
export function tripleKey(t: WhyTriple): string {
  return `${termKey(t.s)} ${termKey(t.p)} ${termKey(t.o)}`;
}

/** Every node of a tree, the root first, depth first in body order. */
export function walk(d: Derivation, out: Derivation[] = []): Derivation[] {
  out.push(d);
  for (const p of d.premises ?? []) walk(p, out);
  return out;
}

/**
 * The triples **Show on graph** draws: the premises of the tree, each once, in the order
 * the tree lists them. The root itself is the edge the person clicked, already drawn.
 */
export function premiseTriples(d: Derivation): WhyTriple[] {
  const seen = new Set<string>([tripleKey(d.triple)]);
  const out: WhyTriple[] = [];
  for (const n of walk(d).slice(1)) {
    // a relation fact is no triple of the data, so the canvas has no edge for it
    if (n.relation) continue;
    const k = tripleKey(n.triple);
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(n.triple);
  }
  return out;
}

/** The asserted leaves of a tree, each once. */
export function leaves(d: Derivation): Derivation[] {
  const seen = new Set<string>();
  return walk(d).filter((n) => {
    if (n.kind !== 'asserted') return false;
    const k = tripleKey(n.triple);
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  });
}

/** The rule's name, with its OWL 2 RL id when it differs and its profile, for a node. */
export function ruleText(d: Derivation): string {
  if (!d.rule) return '';
  const id = d.rule.owl2rl && d.rule.owl2rl !== d.rule.name ? ` (OWL 2 RL ${d.rule.owl2rl})` : '';
  return `${d.rule.name}${id}`;
}

/** A short gloss of well-known rules, as the panel shows beside the name. */
export function ruleGloss(name: string): string {
  const g: Record<string, string> = {
    rdfs2: 'domain',
    rdfs3: 'range',
    rdfs5: 'subproperty chain',
    rdfs7: 'subproperty',
    rdfs9: 'subclass',
    rdfs11: 'subclass chain',
    'cax-sco': 'subclass',
    'prp-dom': 'domain',
    'prp-rng': 'range',
    'prp-spo1': 'subproperty',
    'prp-symp': 'symmetric',
    'prp-trp': 'transitive',
    'prp-inv1': 'inverse',
    'prp-inv2': 'inverse',
    'eq-sym': 'sameAs symmetry',
    'eq-trans': 'sameAs transitivity',
    'scm-sco': 'subclass chain',
    'scm-spo': 'subproperty chain',
  };
  return g[name] ?? '';
}

/** How a node came to hold, in a few words: its rule, graph, or that it is cut. */
export function how(d: Derivation, graphLabel: (g: string) => string = (g) => g): string {
  switch (d.kind) {
    case 'asserted':
      return d.graph ? `asserted · graph ${graphLabel(d.graph)}` : 'asserted · RDFS schema';
    case 'axiom':
      return `axiom${d.rule ? ` · ${d.rule.name}` : ''}`;
    case 'unexplained':
      return 'not explained within the search budget';
    case 'ref':
      return 'derived deeper than shown';
    default: {
      const gloss = d.rule ? ruleGloss(d.rule.name) : '';
      return `derived by ${ruleText(d)}${gloss ? ` (${gloss})` : ''}${d.shared ? ' · as above' : ''}`;
    }
  }
}

/** The most depth an explanation request may ask for, which the server allows. */
export const MAX_DEPTH = 64;

/** The depth a request asks for to expand a cut relation node at `depth`, or `null`. */
export function deeper(current: number | undefined, depth: number): number | null {
  const want = Math.max(current ?? 32, depth) + 32;
  const at = Math.min(MAX_DEPTH, want);
  return at > (current ?? 32) ? at : null;
}

/** The largest id of the given trees, which ids given out later must pass. */
export function maxId(trees: Derivation[]): number {
  return Math.max(0, ...trees.flatMap((t) => walk(t).map((d) => d.id)));
}

/**
 * Replace the node with id `id` in `tree` by `sub` (a `ref` expanded on request). The
 * expansion's answer numbers its nodes from 1 again, so its nodes, and the shared nodes
 * that point at them, move past `floor`, and its root takes `id`. `floor` is the largest
 * id of every tree of the answer, since the panel keys its state by id across trees.
 */
export function graft(
  tree: Derivation,
  id: number,
  sub: Derivation,
  floor = maxId([tree]),
): Derivation {
  const offset = floor;
  const renumber = (d: Derivation, root: boolean): Derivation => ({
    ...d,
    id: root ? id : d.id + offset,
    premises: d.premises?.map((p) => renumber(p, false)),
  });
  // a root is never among its own premises, so no shared node points at it
  const moved = renumber(sub, true);
  const put = (d: Derivation): Derivation => {
    if (d.id === id && !d.shared) return moved;
    if (!d.premises) return d;
    return { ...d, premises: d.premises.map(put) };
  };
  return put(tree);
}

/** The original read of a mixed subtree, or the containing answer for older servers. */
export function readFor(node: Derivation, parent: ReadContext): ReadContext {
  return node.read ?? parent;
}

/** An expansion must retain its commit, source and history-fallback marker. */
export function sameRead(a: ReadContext, b: ReadContext): boolean {
  return a.commit === b.commit && a.source === b.source && !!a.readAtHead === !!b.readAtHead;
}

/** Revision and source identity of a materialized frame whose rows are being explained. */
export type MaterializationPin = {
  /** SHA-256 identity of the pinned materialization source. */
  sourceId: string;
  /** Displayed branch commit of the pinned materialized frame. */
  commit: number;
  /** Commit at which the pinned materialization was produced. */
  producerCommit: number;
  /** Reasoning profile of the pinned materialization. */
  profile: 'rdfs' | 'owl-rl';
};

/**
 * Verify that an explanation returned by `POST /$/reason/{ds}/explain` came from the
 * exact pinned materialization (`sourceId` + `producerCommit`) and that the branch head
 * has not moved since `pin.commit`.
 */
export function matchesPinnedMaterialization(
  explanation: Explanation,
  pin: MaterializationPin,
): { ok: true } | { ok: false; message: string } {
  if (explanation.source !== 'materialized') {
    return {
      ok: false,
      message:
        'The server did not explain this triple from a materialized closure, so it cannot verify the pinned frame.',
    };
  }
  if (!explanation.sourceId) {
    return {
      ok: false,
      message:
        'The explanation response did not include a materialization sourceId, so it cannot be verified against the pinned frame.',
    };
  }
  if (explanation.sourceId !== pin.sourceId) {
    return {
      ok: false,
      message:
        'The active materialization source changed at this commit, so this derivation does not match the pinned frame. Read the frame again.',
    };
  }
  if (explanation.readAtHead) {
    return {
      ok: false,
      message:
        'The pinned materialization commit is no longer in history, so this derivation cannot be verified against the displayed frame.',
    };
  }
  if (explanation.commit !== pin.producerCommit) {
    return {
      ok: false,
      message: `The active materialization moved to commit ${explanation.commit} (displayed frame uses commit ${pin.producerCommit}). Read the frame again to inspect current derivations.`,
    };
  }
  if (explanation.stale) {
    return {
      ok: false,
      message:
        'The branch moved and invalidated the materialization since this frame was loaded. Read the frame again.',
    };
  }
  const expectedSince = pin.commit - pin.producerCommit;
  if (explanation.commitsSince == null || explanation.commitsSince !== expectedSince) {
    return {
      ok: false,
      message: `The branch head moved beyond displayed commit ${pin.commit}, so this derivation cannot be verified against the pinned frame. Read the frame again.`,
    };
  }
  return { ok: true };
}

/**
 * Whether an explanation describes the data of `commit`: it read that commit, or fresh
 * inferences of an earlier one whose inputs have not changed since.
 */
export function explainsCommit(e: Explanation, commit: number): boolean {
  return e.commit === commit || (e.commit < commit && e.stale === false && !e.readAtHead);
}

/** The panel's footer: which derivation of how many, its depth and its commit. */
export function footer(e: Explanation, index: number): string {
  const n = e.trees.length;
  const of = `${index + 1} of ${n}${e.more ? '+' : ''} derivation${n === 1 && !e.more ? '' : 's'}`;
  const t = e.trees[index];
  return `${of} · depth ${t?.depth ?? 0} · from commit ${e.commit}`;
}

/** The note above a stale tree (§2.4), or null for fresh inferences. */
export function staleNote(e: Explanation): string | null {
  if (e.source !== 'materialized') return null;
  // a read at the head describes the current data, whatever the run's freshness
  if (e.readAtHead)
    return 'The commit these inferences were computed at is no longer in the history, so this tree uses the current data.';
  if (e.stale) {
    const since =
      e.commitsSince != null
        ? ` ${e.commitsSince} commit${e.commitsSince === 1 ? '' : 's'} since.`
        : '';
    return `These inferences are out of date. This tree shows them as computed at commit ${e.commit}.${since}`;
  }
  return null;
}

export type WhyNotExplanation = {
  mode: 'whyNot';
  entailed: boolean;
  commit: number;
  rules?: {
    name: string;
    unifier: Record<string, Term>;
    blockedBy?: { call: string; fact?: WhyTriple }[];
  }[];
  hypotheses?: {
    missing: WhyTriple[];
    placeholders: string[];
    tree: Derivation;
    inconsistent?: boolean | null;
    consistencyComplete?: boolean;
  }[];
  complete?: boolean;
};

export function explainMissing(
  ds: string,
  triple: WhyTriple,
  signal?: AbortSignal,
  opts: { maxMissing?: number; maxHypotheses?: number; profile?: string } = {},
): Promise<WhyNotExplanation> {
  return api.json<WhyNotExplanation>(
    `/api/v1/datasets/${encodeURIComponent(ds)}/reasoning/explain`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        triple,
        mode: 'whyNot',
        maxMissing: opts.maxMissing ?? 2,
        maxHypotheses: opts.maxHypotheses ?? 10,
        ...(opts.profile ? { source: 'demand', profile: opts.profile } : {}),
      }),
      signal,
    },
  );
}
