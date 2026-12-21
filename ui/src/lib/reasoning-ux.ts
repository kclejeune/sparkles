// Pure reasoning UX helpers: asserted/inferred/diff hierarchy merging, root-cause
// unsatisfiability clustering, QL rewrite extraction, reasoning mode comparisons,
// owl:sameAs cluster folding, and completeness/stage telemetry.
import type {
  CursorPlan,
  Derivation,
  DiagnosticFinding,
  ExplainResult,
  JustificationInputs,
  OwlQlStatus,
  PlanNode,
  ReasoningStatus,
  ReasonInputs,
  SparklesResult,
  Term,
} from './api';
import { errorMessage } from './api';
import type { Classification, TaxonomyNode } from './ontology';
import { OWL_NOTHING, OWL_THING } from './ontology';
import type { GEdge, GNode } from './components/GraphView.svelte';

/** Start from the recorded policy, including a deliberate zero import limit. */
export function editableReasonInputs(recorded?: ReasonInputs): ReasonInputs {
  return {
    dataGraphs: [...(recorded?.dataGraphs ?? ['default'])],
    ontologyGraphs: [...(recorded?.ontologyGraphs ?? [])],
    imports: recorded?.imports ?? 'dataset',
    locationMapping: recorded?.locationMapping,
    skipImports: [...(recorded?.skipImports ?? [])],
    maxImports: recorded?.maxImports ?? 100,
  };
}

export function validImportLimit(limit: number | undefined): boolean {
  return limit !== undefined && Number.isInteger(limit) && limit >= 0 && limit <= 1000;
}

export const OWL_SAME_AS = 'http://www.w3.org/2002/07/owl#sameAs';
export const RDFS_SUBCLASS_OF = 'http://www.w3.org/2000/01/rdf-schema#subClassOf';
export const OWL_EQUIVALENT_CLASS = 'http://www.w3.org/2002/07/owl#equivalentClass';
export const OWL_DISJOINT_WITH = 'http://www.w3.org/2002/07/owl#disjointWith';

export type HierarchyViewMode = 'asserted' | 'inferred' | 'diff';
export type HierarchyEdgeOrigin = 'asserted' | 'inferred' | 'redundant' | 'unknown';
export type UnsatRole = 'root' | 'downstream';

/** Maximum chain hops materialized per downstream entry to keep large-chain memory O(N). */
const MAX_CHAIN_HOPS = 64;

// --- Class Justification Scope & Error Helpers ----------------------------------------

/**
 * Build explicit `inputs` for `POST /$/reason/{ds}/justify` matching an ontology view's
 * graph and `owl:imports` selection.
 */
export function buildClassJustificationInputs(
  graph: string | null | undefined,
  imports?: boolean,
): JustificationInputs {
  const g = graph && graph !== 'default' ? graph : 'default';
  return {
    dataGraphs: [g],
    imports: imports === false ? 'none' : 'dataset',
  };
}

/**
 * Short scope notice displayed when justifying an OWL classification's unsatisfiable class
 * via the OWL 2 RL justification endpoint.
 */
export function classJustificationScopeNotice(
  tier: string | null | undefined,
  graph: string | null | undefined,
  imports?: boolean,
): string {
  const graphLabel = graph && graph !== 'default' ? graph : 'the default graph';
  const importsLabel = imports === false ? 'without owl:imports' : 'with dataset owl:imports';
  const tierLabel = tier ? `OWL ${tier.toUpperCase()}` : 'OWL';
  return `Justification runs under OWL 2 RL on ${graphLabel} (${importsLabel}). ${tierLabel} unsatisfiability relying on constructs outside OWL 2 RL may not yield an RL support.`;
}

/**
 * Translate justification endpoint errors into clear inline messages, specifically
 * explaining the 4xx "no recorded materialization" error.
 */
export function formatJustificationError(failure: unknown): string {
  const raw = errorMessage(failure);
  if (/recorded materialization|explicit program/i.test(raw)) {
    return 'RL justification requires a recorded materialization on this dataset or an explicit reasoning profile (such as OWL 2 RL). Materialize the dataset first or pass an explicit profile.';
  }
  return raw;
}

// --- Iterative Tarjan SCC -------------------------------------------------------------

/**
 * Iterative Tarjan strongly connected components algorithm using an explicit call stack
 * so chains of 10,000+ nodes never overflow the JavaScript call stack.
 *
 * Emits SCCs in reverse topological order: for any edge `u -> v` between distinct SCCs,
 * `sccOf(v) < sccOf(u)`.
 */
function tarjanScc(
  nodes: readonly string[],
  adj: ReadonlyMap<string, readonly string[]>,
): { sccs: string[][]; sccOf: Map<string, number> } {
  let nextIndex = 0;
  const indices = new Map<string, number>();
  const lowlink = new Map<string, number>();
  const onStack = new Set<string>();
  const stack: string[] = [];
  const sccs: string[][] = [];
  const sccOf = new Map<string, number>();

  type Frame = { v: string; neighbors: readonly string[]; i: number };
  const callStack: Frame[] = [];

  for (const start of nodes) {
    if (indices.has(start)) continue;

    indices.set(start, nextIndex);
    lowlink.set(start, nextIndex);
    nextIndex++;
    stack.push(start);
    onStack.add(start);
    callStack.push({ v: start, neighbors: adj.get(start) ?? [], i: 0 });

    while (callStack.length > 0) {
      const frame = callStack[callStack.length - 1];
      if (frame.i < frame.neighbors.length) {
        const w = frame.neighbors[frame.i++];
        if (!indices.has(w)) {
          indices.set(w, nextIndex);
          lowlink.set(w, nextIndex);
          nextIndex++;
          stack.push(w);
          onStack.add(w);
          callStack.push({ v: w, neighbors: adj.get(w) ?? [], i: 0 });
        } else if (onStack.has(w)) {
          const wIdx = indices.get(w)!;
          if (wIdx < lowlink.get(frame.v)!) lowlink.set(frame.v, wIdx);
        }
      } else {
        const vLow = lowlink.get(frame.v)!;
        if (vLow === indices.get(frame.v)!) {
          const comp: string[] = [];
          for (;;) {
            const w = stack.pop()!;
            onStack.delete(w);
            comp.push(w);
            if (w === frame.v) break;
          }
          comp.sort();
          const id = sccs.length;
          sccs.push(comp);
          for (const m of comp) sccOf.set(m, id);
        }
        callStack.pop();
        if (callStack.length > 0) {
          const parent = callStack[callStack.length - 1];
          if (vLow < lowlink.get(parent.v)!) lowlink.set(parent.v, vLow);
        }
      }
    }
  }

  return { sccs, sccOf };
}

export type RootUnsatEntry = {
  /** Representative IRI (first member in sorted order). */
  iri: string;
  /** All classes in the strongly connected root component (usually 1, >1 for cyclic roots). */
  members: string[];
  /** Number of downstream classes whose unsatisfiability propagates from this root. */
  downstreamCount: number;
  /** Direct and transitive downstream unsatisfiable class IRIs. */
  downstream: string[];
};

export type DownstreamUnsatEntry = {
  iri: string;
  /** Root unsatisfiable representative IRI(s) this class inherits unsatisfiability from. */
  causedBy: string[];
  /** Shortest asserted subsumption/dependency path from `iri` up to a root cause. */
  chain: string[];
};

export type UnsatClusterReport = {
  total: number;
  /** False when asserted parent coverage was incomplete or materialized shortcuts prevented root-cause clustering. */
  clustered?: boolean;
  /** Flat list of unsatisfiable classes when `clustered === false`. */
  unclustered?: string[];
  /** Optional explanation displayed when `clustered === false`. */
  unclusteredReason?: string;
  roots: RootUnsatEntry[];
  downstream: DownstreamUnsatEntry[];
  /** Fast lookup from any unsatisfiable class IRI to its role. */
  roleOf: Map<string, UnsatRole>;
  /** Fast lookup from downstream class IRI to its root cause IRIs. */
  causesOf: Map<string, string[]>;
};

/**
 * Partition unsatisfiable classes into Root Unsatisfiable causes vs Downstream / Propagated
 * unsatisfiable classes using iterative Tarjan SCC condensation over the asserted
 * superclass/dependency subgraph restricted to the unsatisfiable set.
 *
 * A class (or cycle of classes) in `unsatisfiable` that has no asserted superclass or
 * dependency in another unsatisfiable component is a hierarchy root. Only the proof
 * establishes whether a particular assertion contributes to unsatisfiability.
 */
export function clusterUnsatisfiableClasses(
  unsatisfiable: readonly string[],
  assertedParents: ReadonlyMap<string, readonly string[]>,
): UnsatClusterReport {
  const unique = [...new Set(unsatisfiable.filter((c) => c && c !== OWL_NOTHING))].sort();
  const unsatSet = new Set(unique);
  const roleOf = new Map<string, UnsatRole>();
  const causesOf = new Map<string, string[]>();

  if (!unique.length) {
    return { total: 0, clustered: true, roots: [], downstream: [], roleOf, causesOf };
  }

  // Build adjacency: class -> unsatisfiable asserted parents (excluding self-loops).
  const parentsInUnsat = new Map<string, string[]>();
  const childrenInUnsat = new Map<string, string[]>();
  for (const c of unique) {
    const ps = [
      ...new Set((assertedParents.get(c) ?? []).filter((p) => p !== c && unsatSet.has(p))),
    ].sort();
    parentsInUnsat.set(c, ps);
    for (const p of ps) {
      let kids = childrenInUnsat.get(p);
      if (!kids) {
        kids = [];
        childrenInUnsat.set(p, kids);
      }
      kids.push(c);
    }
  }

  // Iterative Tarjan SCC on (unique, parentsInUnsat).
  // Emitted in reverse topological order: for any edge cid -> pid, pid < cid.
  const { sccs, sccOf } = tarjanScc(unique, parentsInUnsat);

  // Condensation DAG edges: compId -> set of parent compIds
  const compParents = sccs.map(() => new Set<number>());
  for (const c of unique) {
    const cid = sccOf.get(c)!;
    for (const p of parentsInUnsat.get(c) ?? []) {
      const pid = sccOf.get(p)!;
      if (pid !== cid) compParents[cid].add(pid);
    }
  }

  // Root SCCs are sinks in the parent-pointer condensation DAG (no unsatisfiable parent outside the SCC).
  const rootSccIds = new Set<number>();
  for (let i = 0; i < sccs.length; i++) {
    if (compParents[i].size === 0) rootSccIds.add(i);
  }

  // Iterative bottom-up computation of reachable root SCCs using Tarjan's reverse topological order.
  const reachableRoots: Set<number>[] = new Array(sccs.length);
  for (let cid = 0; cid < sccs.length; cid++) {
    if (rootSccIds.has(cid)) {
      reachableRoots[cid] = new Set([cid]);
      continue;
    }
    const parents = compParents[cid];
    if (parents.size === 1) {
      const [onlyPid] = parents;
      reachableRoots[cid] = reachableRoots[onlyPid];
      continue;
    }
    const out = new Set<number>();
    for (const pid of parents) {
      for (const r of reachableRoots[pid]) out.add(r);
    }
    reachableRoots[cid] = out;
  }

  const rootMemberSet = new Set<string>();
  const rootRepByScc = new Map<number, string>();
  const downstreamByRoot = new Map<string, string[]>();

  for (const rid of rootSccIds) {
    const rep = sccs[rid][0];
    rootRepByScc.set(rid, rep);
    downstreamByRoot.set(rep, []);
    for (const m of sccs[rid]) {
      rootMemberSet.add(m);
      roleOf.set(m, 'root');
    }
  }

  // Single O(V + E) multi-source reverse BFS from all root members to compute exact
  // shortest distances and parent pointers to the nearest root cause.
  const distToRoot = new Map<string, number>();
  const nextHopToRoot = new Map<string, string>();
  const nearestRoot = new Map<string, string>();
  const bfsQueue: string[] = [];
  for (const r of [...rootMemberSet].sort()) {
    distToRoot.set(r, 0);
    nearestRoot.set(r, r);
    bfsQueue.push(r);
  }
  for (let head = 0; head < bfsQueue.length; head++) {
    const cur = bfsQueue[head];
    const nextDist = distToRoot.get(cur)! + 1;
    const curRoot = nearestRoot.get(cur)!;
    for (const child of childrenInUnsat.get(cur) ?? []) {
      if (distToRoot.has(child)) continue;
      distToRoot.set(child, nextDist);
      nextHopToRoot.set(child, cur);
      nearestRoot.set(child, curRoot);
      bfsQueue.push(child);
    }
  }

  function shortestChainToRoot(start: string): string[] {
    const dist = distToRoot.get(start);
    if (dist == null || dist === 0) return [start];
    const path: string[] = [start];
    let cur = start;
    const maxSteps = Math.min(dist, MAX_CHAIN_HOPS);
    for (let step = 0; step < maxSteps; step++) {
      const next = nextHopToRoot.get(cur);
      if (!next) break;
      path.push(next);
      cur = next;
    }
    const terminalRoot = nearestRoot.get(start);
    if (dist > MAX_CHAIN_HOPS && terminalRoot && path[path.length - 1] !== terminalRoot) {
      path[path.length - 1] = terminalRoot;
    }
    return path;
  }

  const downstream: DownstreamUnsatEntry[] = [];
  for (const c of unique) {
    const cid = sccOf.get(c)!;
    if (rootSccIds.has(cid)) continue;
    roleOf.set(c, 'downstream');
    const causedBy = [...reachableRoots[cid]].map((rid) => rootRepByScc.get(rid)!).sort();
    causesOf.set(c, causedBy);
    for (const rep of causedBy) {
      downstreamByRoot.get(rep)!.push(c);
    }
    downstream.push({
      iri: c,
      causedBy,
      chain: shortestChainToRoot(c),
    });
  }

  const roots: RootUnsatEntry[] = [...rootSccIds]
    .map((rid) => {
      const members = sccs[rid];
      const iri = members[0];
      const ds = (downstreamByRoot.get(iri) ?? []).sort();
      return {
        iri,
        members,
        downstreamCount: ds.length,
        downstream: ds,
      };
    })
    .sort((a, b) => b.downstreamCount - a.downstreamCount || a.iri.localeCompare(b.iri));

  downstream.sort(
    (a, b) =>
      (distToRoot.get(a.iri) ?? a.chain.length) - (distToRoot.get(b.iri) ?? b.chain.length) ||
      a.iri.localeCompare(b.iri),
  );

  return {
    total: unique.length,
    clustered: true,
    roots,
    downstream,
    roleOf,
    causesOf,
  };
}

/**
 * Build a root-cause unsatisfiability report from `unsatisfiable-class` diagnostics findings.
 * Uses the server's `evidence.path` (`[c, p1, ..., root, owl:Nothing]`, see
 * `diagnostics.rs::path_to_nothing`) so propagated classes are grouped under their actual
 * root cause rather than every finding appearing as an independent root.
 *
 * When materialized inferences are active, `diagnostics.rs::path_to_nothing` can emit direct
 * 2-node `[C, owl:Nothing]` shortcuts even for asserted `Child ⊑ Root ⊑ owl:Nothing`. In that
 * case (or when multiple 2-node `[C, owl:Nothing]` paths appear without asserted-only
 * confirmation), root-cause clustering is withheld (`clustered: false`) with an explicit note
 * rather than falsely claiming independent roots.
 */
export function clusterDiagnosticUnsatFindings(
  findings: readonly (Pick<DiagnosticFinding, 'check' | 'focus' | 'evidence'> &
    Partial<Pick<DiagnosticFinding, 'basis'>>)[],
  options?: {
    /**
     * Whether the diagnostics report included materialized inferences
     * (`report.scope.inferences.included`).
     */
    inferencesIncluded?: boolean;
  },
): UnsatClusterReport {
  const unsatFindings = findings.filter((f) => f.check === 'unsatisfiable-class');
  if (!unsatFindings.length) {
    return {
      total: 0,
      clustered: true,
      roots: [],
      downstream: [],
      roleOf: new Map(),
      causesOf: new Map(),
    };
  }

  const unsatIris = new Set<string>();
  const parentHints = new Map<string, Set<string>>();
  let shortPathFindings = 0;
  let missingPathFindings = 0;
  let anyUsesInferences = false;

  const addParent = (child: string, parent: string) => {
    if (!child || !parent || child === parent) return;
    if (child === OWL_NOTHING || parent === OWL_NOTHING) return;
    let set = parentHints.get(child);
    if (!set) {
      set = new Set();
      parentHints.set(child, set);
    }
    set.add(parent);
  };

  const toTerms = (v: Term | Term[] | undefined): Term[] => (!v ? [] : Array.isArray(v) ? v : [v]);

  for (const f of unsatFindings) {
    if (f.basis === 'uses-inferences') anyUsesInferences = true;
    if (f.focus.type === 'uri' && f.focus.value !== OWL_NOTHING) {
      unsatIris.add(f.focus.value);
    }
    const pathTerms = toTerms(f.evidence.path);
    if (pathTerms.length >= 2) {
      // Server emits `path` as `[c, p1, p2, ..., root, owl:Nothing]` along rdfs:subClassOf.
      let addedEdge = false;
      for (let i = 0; i < pathTerms.length; i++) {
        const cur = pathTerms[i];
        if (cur.type === 'uri' && cur.value !== OWL_NOTHING) {
          unsatIris.add(cur.value);
        }
        if (i + 1 < pathTerms.length) {
          const next = pathTerms[i + 1];
          if (cur.type === 'uri' && next.type === 'uri') {
            if (
              cur.value !== next.value &&
              cur.value !== OWL_NOTHING &&
              next.value !== OWL_NOTHING
            ) {
              addedEdge = true;
            }
            addParent(cur.value, next.value);
          }
        }
      }
      if (!addedEdge) shortPathFindings++;
      continue;
    }
    // Fallback for custom evidence keys naming superclasses/parents when `path` is absent.
    let addedFallback = false;
    if (f.focus.type === 'uri') {
      for (const [k, v] of Object.entries(f.evidence)) {
        if (!/super|parent|class/i.test(k)) continue;
        for (const t of toTerms(v)) {
          if (
            t.type === 'uri' &&
            t.value !== f.focus.value &&
            t.value !== OWL_NOTHING &&
            f.focus.value !== OWL_NOTHING
          ) {
            addedFallback = true;
          }
          if (t.type === 'uri') addParent(f.focus.value, t.value);
        }
      }
    }
    if (!addedFallback) missingPathFindings++;
  }

  const unique = [...unsatIris].sort();
  if (!unique.length) {
    return {
      total: 0,
      clustered: true,
      roots: [],
      downstream: [],
      roleOf: new Map(),
      causesOf: new Map(),
    };
  }

  const materializedActive = options?.inferencesIncluded === true || anyUsesInferences;
  const unverifiedShortcuts =
    options?.inferencesIncluded !== false && shortPathFindings + missingPathFindings >= 2;
  const missingAssertedPaths = missingPathFindings > 0 && unique.length > 1;

  if (materializedActive || unverifiedShortcuts || missingAssertedPaths) {
    const unclusteredReason = materializedActive
      ? 'Root-cause clustering is withheld when materialized inferences are included because direct rdfs:subClassOf shortcuts to owl:Nothing can hide asserted subclass chains. Re-run checks without inferences to inspect asserted chains.'
      : 'Root-cause clustering is withheld because direct [class, owl:Nothing] paths without asserted-only subclass edges cannot verify independent root causes.';
    return {
      total: unique.length,
      clustered: false,
      unclustered: unique,
      unclusteredReason,
      roots: [],
      downstream: [],
      roleOf: new Map(),
      causesOf: new Map(),
    };
  }

  const parentMap = new Map<string, string[]>();
  for (const [child, parents] of parentHints) {
    parentMap.set(child, [...parents].sort());
  }
  return clusterUnsatisfiableClasses(unique, parentMap);
}

/**
 * Snapshot of a lazy asserted `LevelTree` used to compute partial asserted hierarchy coverage.
 */
export type AssertedLevelSnapshot = {
  levels: Readonly<Record<string, readonly string[]>>;
  counts: Readonly<Record<string, number>>;
  clipped: Readonly<Record<string, number>>;
};

export type AssertedClassCoverage = {
  parents: Map<string, string[]>;
  loadedParents: Set<string>;
  knownChildren: Set<string>;
  /**
   * Always `false`: a root traversal from the browse endpoint can omit disconnected cycles or
   * return only ontology-declared roots, so it never proves dataset-wide asserted coverage.
   */
  complete: false;
};

/**
 * Collect asserted parent edges and loaded-subtree coverage from a lazy Class `LevelTree`.
 * Unseen nodes/edges are never marked dataset-complete (`complete` is always `false`) so
 * omitted cycles or undeclared classes stay `'unknown'` instead of falsely `+inferred` or
 * falsely promoted to root causes.
 */
export function collectAssertedLevelCoverage(
  lv: AssertedLevelSnapshot | null | undefined,
  frame?: { iri: string; superClasses: readonly string[] } | null,
): AssertedClassCoverage {
  if (!lv) {
    return {
      parents: new Map<string, string[]>(),
      loadedParents: new Set<string>(),
      knownChildren: new Set<string>(),
      complete: false,
    };
  }
  const childMap = new Map<string, string[]>();
  const loadedParents = new Set<string>();
  const roots = [...(lv.levels[''] ?? [])];
  const seen = new Set<string>();
  const visit = (id: string) => {
    if (seen.has(id)) return;
    seen.add(id);
    const count = lv.counts[id];
    const isLoaded = id in lv.levels;
    const isClipped = id in lv.clipped;
    if ((isLoaded || count === 0) && !isClipped) {
      loadedParents.add(id);
    }
    if (isLoaded) {
      const kids = lv.levels[id] ?? [];
      if (kids.length) {
        childMap.set(id, [...kids]);
        for (const k of kids) visit(k);
      }
    }
  };
  for (const r of roots) visit(r);
  for (const [id, kids] of Object.entries(lv.levels)) {
    if (!id) continue;
    if (!(id in lv.clipped)) loadedParents.add(id);
    if (kids.length && !childMap.has(id)) childMap.set(id, [...kids]);
  }
  const parents = parentsFromChildrenMap(roots, childMap);
  const knownChildren = new Set<string>();
  if (frame?.iri) {
    const merged = [...new Set([...(parents.get(frame.iri) ?? []), ...frame.superClasses])].sort();
    if (merged.length || !parents.has(frame.iri)) {
      parents.set(frame.iri, merged);
    }
    knownChildren.add(frame.iri);
  }
  return { parents, loadedParents, knownChildren, complete: false };
}

// --- Asserted / Inferred / Diff Hierarchy Merger --------------------------------------

export type ClassDiffMeta = {
  iri: string;
  assertedParents: string[];
  inferredParents: string[];
  /** Direct inferred parents confirmed absent from assertedParents. */
  newParents: string[];
  /** Direct inferred parents under unloaded asserted subtrees whose asserted status is unknown. */
  uncomparedParents: string[];
  /** Asserted parents not kept as direct inferred parents (e.g., superseded or redundant). */
  supersededParents: string[];
  /** Other classes in the same inferred equivalence class. */
  equivalents: string[];
  equivalentCount?: number;
  /** Known asserted disjoint partner classes, when available. */
  disjoints: string[];
  unsatisfiable: boolean;
  unsatRole: UnsatRole | null;
  open: boolean;
};

export type MergedHierarchy = {
  mode: HierarchyViewMode;
  roots: string[];
  children: Map<string, string[]>;
  /** Keyed by `${parent}\0${child}` (with parent = '' for roots). */
  edgeOrigin: Map<string, HierarchyEdgeOrigin>;
  meta: Map<string, ClassDiffMeta>;
  unsatReport: UnsatClusterReport;
  stats: {
    totalClasses: number;
    newInferredEdges: number;
    uncomparedInferredEdges: number;
    redundantAssertedEdges: number;
    equivalentGroups: number;
    unsatisfiableTotal: number;
    rootUnsatisfiable: number;
    downstreamUnsatisfiable: number;
  };
};

export function edgeKey(parent: string | null, child: string): string {
  return `${parent ?? ''}\0${child}`;
}

/**
 * Extract asserted direct parent relationships from a parent->children map.
 */
export function parentsFromChildrenMap(
  roots: readonly string[],
  children: ReadonlyMap<string, readonly string[]>,
): Map<string, string[]> {
  const parents = new Map<string, Set<string>>();
  for (const r of roots) {
    if (!parents.has(r)) parents.set(r, new Set());
  }
  for (const [p, kids] of children) {
    if (!parents.has(p)) parents.set(p, new Set());
    for (const c of kids) {
      if (c === p) continue;
      const set = parents.get(c) ?? new Set<string>();
      set.add(p);
      parents.set(c, set);
    }
  }
  const out = new Map<string, string[]>();
  for (const [k, v] of parents) out.set(k, [...v].sort());
  return out;
}

/**
 * Merge asserted class hierarchy with an OWL classification taxonomy for
 * Asserted / Inferred / Diff tree rendering.
 */
export function mergeHierarchyDiff(input: {
  mode: HierarchyViewMode;
  assertedParents: ReadonlyMap<string, readonly string[]>;
  /**
   * Optional set of parent class IRIs whose complete asserted child list has been loaded
   * (e.g. from a lazy-loaded `LevelTree`). When provided alongside a partial asserted tree,
   * an inferred edge `p -> c` absent from `assertedParents` is marked `'inferred'` only if
   * `p` is in this set (or `c` is in `assertedParentsKnown`); otherwise it is treated as
   * `'unknown'` (uncompared) rather than falsely flagged as `+inferred`.
   */
  assertedChildrenLoaded?: ReadonlySet<string>;
  /**
   * Optional set of child class IRIs whose complete asserted parent list is known (for
   * example, a term and its ancestors from `hierarchy?ancestors=true` or an entity frame).
   */
  assertedParentsKnown?: ReadonlySet<string>;
  /**
   * Whether `assertedParents` covers the entire ontology. Defaults to `true` when neither
   * `assertedChildrenLoaded` nor `assertedParentsKnown` is supplied, and `false` otherwise.
   */
  assertedComplete?: boolean;
  classification: Pick<Classification, 'nodes' | 'unsatisfiable' | 'incomplete'> | null;
  disjoints?: ReadonlyMap<string, readonly string[]>;
}): MergedHierarchy {
  const {
    mode,
    assertedParents,
    assertedChildrenLoaded,
    assertedParentsKnown,
    classification,
    disjoints,
  } = input;
  const hasPartialScope =
    assertedChildrenLoaded !== undefined || assertedParentsKnown !== undefined;
  const isAssertedComplete = input.assertedComplete ?? !hasPartialScope;
  const incompleteSet = new Set(classification?.incomplete ?? []);
  const unsatList = classification?.unsatisfiable ?? [];
  const uniqueUnsat = [...new Set(unsatList.filter((c) => c && c !== OWL_NOTHING))].sort();
  const unsatSet = new Set(uniqueUnsat);

  const unsatParentsComplete =
    isAssertedComplete ||
    uniqueUnsat.length === 0 ||
    (assertedChildrenLoaded !== undefined &&
      uniqueUnsat.every((u) => assertedChildrenLoaded.has(u))) ||
    (assertedParentsKnown !== undefined && uniqueUnsat.every((u) => assertedParentsKnown.has(u)));

  const unsatReport: UnsatClusterReport = unsatParentsComplete
    ? clusterUnsatisfiableClasses(uniqueUnsat, assertedParents)
    : {
        total: uniqueUnsat.length,
        clustered: false,
        unclustered: uniqueUnsat,
        roots: [],
        downstream: [],
        roleOf: new Map(),
        causesOf: new Map(),
      };

  // Extract inferred direct parents and equivalences per class from taxonomy nodes.
  const inferredParentsMap = new Map<string, Set<string>>();
  const equivalentsMap = new Map<string, string[]>();
  const nodeById = new Map<number, TaxonomyNode>();
  let equivalentGroups = 0;

  if (classification) {
    for (const n of classification.nodes) nodeById.set(n.node, n);
    for (const n of classification.nodes) {
      const named = n.classes.filter((c) => c !== OWL_THING && c !== OWL_NOTHING);
      const equivalent = named.length > 1 && !n.classes.includes(OWL_NOTHING);
      if (equivalent) equivalentGroups++;
      for (const c of named) {
        if (equivalent) {
          equivalentsMap.set(c, named);
        }
        const ps = inferredParentsMap.get(c) ?? new Set<string>();
        for (const pNodeId of n.parents) {
          const pNode = nodeById.get(pNodeId);
          if (!pNode) continue;
          const pRep = pNode.classes.find((x) => x !== OWL_THING && x !== OWL_NOTHING);
          if (pRep && pRep !== c) ps.add(pRep);
        }
        for (const pIri of n.parentClasses ?? []) {
          if (pIri && pIri !== OWL_THING && pIri !== OWL_NOTHING && pIri !== c) ps.add(pIri);
        }
        inferredParentsMap.set(c, ps);
      }
    }
  }

  // Universe of named classes
  const allClasses = new Set<string>();
  for (const [c, ps] of assertedParents) {
    if (c !== OWL_THING && c !== OWL_NOTHING) allClasses.add(c);
    for (const p of ps) {
      if (p !== OWL_THING && p !== OWL_NOTHING) allClasses.add(p);
    }
  }
  for (const [c, ps] of inferredParentsMap) {
    allClasses.add(c);
    for (const p of ps) allClasses.add(p);
  }
  for (const c of unsatSet) allClasses.add(c);

  const meta = new Map<string, ClassDiffMeta>();
  const children = new Map<string, Set<string>>();
  const activeParents = new Map<string, Set<string>>();
  const edgeOrigin = new Map<string, HierarchyEdgeOrigin>();
  const hasParent = new Set<string>();
  let newInferredEdges = 0;
  let uncomparedInferredEdges = 0;
  let redundantAssertedEdges = 0;

  const addEdge = (parent: string, child: string, origin: HierarchyEdgeOrigin) => {
    if (parent === child) return;
    const set = children.get(parent) ?? new Set<string>();
    set.add(child);
    children.set(parent, set);
    const pSet = activeParents.get(child) ?? new Set<string>();
    pSet.add(parent);
    activeParents.set(child, pSet);
    edgeOrigin.set(edgeKey(parent, child), origin);
    hasParent.add(child);
  };

  for (const c of allClasses) {
    const aParents = [
      ...new Set(
        (assertedParents.get(c) ?? []).filter(
          (p) => p !== c && p !== OWL_THING && p !== OWL_NOTHING,
        ),
      ),
    ].sort();
    const aSet = new Set(aParents);
    const iParents = [...(inferredParentsMap.get(c) ?? new Set<string>())].sort();
    const iSet = new Set(iParents);

    const newParents: string[] = [];
    const uncomparedParents: string[] = [];
    for (const p of iParents) {
      if (aSet.has(p)) continue;
      const canCompare =
        isAssertedComplete ||
        (assertedChildrenLoaded?.has(p) ?? false) ||
        (assertedParentsKnown?.has(c) ?? false);
      if (canCompare) newParents.push(p);
      else uncomparedParents.push(p);
    }
    const supersededParents = classification ? aParents.filter((p) => !iSet.has(p)) : [];

    newInferredEdges += newParents.length;
    uncomparedInferredEdges += uncomparedParents.length;
    redundantAssertedEdges += supersededParents.length;

    meta.set(c, {
      iri: c,
      assertedParents: aParents,
      inferredParents: iParents,
      newParents,
      uncomparedParents,
      supersededParents,
      // The tree only needs the group size. Materialize peers only for a detail read.
      get equivalents() {
        return equivalentsMap.get(c)?.filter((other) => other !== c) ?? [];
      },
      equivalentCount: (equivalentsMap.get(c)?.length ?? 1) - 1,
      disjoints: [...new Set((disjoints?.get(c) ?? []).filter((d) => d !== c))].sort(),
      unsatisfiable: unsatSet.has(c),
      unsatRole: unsatReport.roleOf.get(c) ?? null,
      open: incompleteSet.has(c),
    });

    if (mode === 'asserted' || !classification) {
      for (const p of aParents) addEdge(p, c, 'asserted');
    } else if (mode === 'inferred') {
      for (const p of iParents) {
        if (aSet.has(p)) addEdge(p, c, 'asserted');
        else if (
          isAssertedComplete ||
          (assertedChildrenLoaded?.has(p) ?? false) ||
          (assertedParentsKnown?.has(c) ?? false)
        )
          addEdge(p, c, 'inferred');
        else addEdge(p, c, 'unknown');
      }
    } else {
      // diff mode: keep asserted edges (marking superseded ones) AND overlay inferred edges
      for (const p of aParents) {
        addEdge(p, c, iSet.has(p) ? 'asserted' : 'redundant');
      }
      for (const p of newParents) {
        addEdge(p, c, 'inferred');
      }
      for (const p of uncomparedParents) {
        addEdge(p, c, 'unknown');
      }
    }
  }

  // Roots: classes with no parent in the active mode (unsatisfiable classes with no parent stay visible as roots)
  const sortedClasses = [...allClasses].sort();
  const roots: string[] = [];
  for (const c of sortedClasses) {
    if (!hasParent.has(c)) {
      roots.push(c);
      edgeOrigin.set(edgeKey(null, c), 'asserted');
    }
  }

  // Promote deterministic cycle roots for any disconnected cycles unreachable from natural roots.
  const reachable = new Set<string>();
  const markReachable = (starts: readonly string[]) => {
    const queue = [...starts];
    for (const s of starts) reachable.add(s);
    for (let head = 0; head < queue.length; head++) {
      const cur = queue[head];
      for (const child of children.get(cur) ?? []) {
        if (!reachable.has(child)) {
          reachable.add(child);
          queue.push(child);
        }
      }
    }
  };
  markReachable(roots);

  if (reachable.size < allClasses.size) {
    const unreachable = sortedClasses.filter((c) => !reachable.has(c));
    const unreachableSet = new Set(unreachable);
    const parentAdj = new Map<string, string[]>();
    for (const c of unreachable) {
      const ps = [...(activeParents.get(c) ?? [])].filter((p) => unreachableSet.has(p)).sort();
      parentAdj.set(c, ps);
    }
    // Source cycles in parent->child order are sink SCCs in the parent-pointer graph.
    const { sccs, sccOf } = tarjanScc(unreachable, parentAdj);
    const cycleSeeds: string[] = [];
    for (let sid = 0; sid < sccs.length; sid++) {
      let hasExternalParent = false;
      for (const m of sccs[sid]) {
        for (const p of parentAdj.get(m) ?? []) {
          if (sccOf.get(p) !== sid) {
            hasExternalParent = true;
            break;
          }
        }
        if (hasExternalParent) break;
      }
      if (!hasExternalParent) {
        cycleSeeds.push(sccs[sid][0]);
      }
    }
    cycleSeeds.sort();
    for (const seed of cycleSeeds) {
      if (!reachable.has(seed)) {
        roots.push(seed);
        edgeOrigin.set(edgeKey(null, seed), 'asserted');
        markReachable([seed]);
      }
    }
    roots.sort();
  }

  const childrenArr = new Map<string, string[]>();
  for (const [p, set] of children) {
    childrenArr.set(p, [...set].sort());
  }

  return {
    mode,
    roots,
    children: childrenArr,
    edgeOrigin,
    meta,
    unsatReport,
    stats: {
      totalClasses: allClasses.size,
      newInferredEdges,
      uncomparedInferredEdges,
      redundantAssertedEdges,
      equivalentGroups,
      unsatisfiableTotal: unsatReport.total,
      rootUnsatisfiable: unsatReport.roots.length,
      downstreamUnsatisfiable: unsatReport.downstream.length,
    },
  };
}

/** Format compact badge text and tone for a class node in Diff / Inferred hierarchy trees. */
export function diffNodeBadge(
  m: ClassDiffMeta | undefined,
  mode: HierarchyViewMode,
  origin?: HierarchyEdgeOrigin,
): { text: string | null; tone: 'warn' | 'danger' | null } {
  if (!m) return { text: null, tone: null };
  const parts: string[] = [];
  let tone: 'warn' | 'danger' | null = null;

  if (m.unsatisfiable) {
    parts.push(m.unsatRole === 'root' ? 'Unsat root' : 'Unsat');
    tone = m.unsatRole === 'root' ? 'danger' : 'warn';
  }
  if (origin) {
    parts.push(
      origin === 'unknown' ? 'uncompared' : origin === 'redundant' ? 'asserted only' : origin,
    );
    if (origin === 'inferred') tone ??= 'warn';
  } else if (mode !== 'asserted' && m.newParents.length > 0) {
    parts.push(`+${m.newParents.length} inferred`);
    if (!tone) tone = 'warn';
  }
  const peers = m.equivalentCount ?? m.equivalents.length;
  if (peers > 0) {
    parts.push(`≡ ${peers + 1}`);
  }
  if (m.disjoints.length > 0) {
    parts.push(`⊥ ${m.disjoints.length}`);
  }
  if (m.open) {
    parts.push('open');
    if (!tone) tone = 'warn';
  }
  return { text: parts.length ? parts.join(' · ') : null, tone };
}

// --- QL Rewrite & Query-Time Plan Inspector -------------------------------------------

export type RewriteOperatorInfo = {
  id: string;
  op: string;
  description: string;
  branches: number | null;
  derived: number | null;
  tables: number | null;
  cached: number | null;
  timeMs: number | null;
};

export type QlRewriteSummary = {
  hasReasoningOps: boolean;
  isQlRewrite: boolean;
  operators: RewriteOperatorInfo[];
  totalBranches: number;
  unionCount: number;
  derivation: Derivation | null;
  owlQl: OwlQlStatus | null;
  algebraText: string | null;
};

/**
 * Count structural `union` algebra operators in an SSE S-expression string,
 * skipping string literals, IRIs (`<...>`), comments, variables, and prefixed names.
 */
function countUnionsInSse(src: string): number {
  let count = 0;
  let i = 0;
  const n = src.length;
  let afterOpenParen = false;

  while (i < n) {
    const ch = src[i];
    if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r') {
      i++;
      continue;
    }
    if (ch === '(') {
      afterOpenParen = true;
      i++;
      continue;
    }
    if (ch === ')') {
      afterOpenParen = false;
      i++;
      continue;
    }
    if (ch === '#') {
      // Skip line comment
      while (i < n && src[i] !== '\n') i++;
      continue;
    }
    if (ch === '<') {
      // Only scan `<...>` as an IRI token when `<` is followed by a valid IRIREF start
      // character and closes with `>` without crossing disallowed IRIREF characters
      // (W3C SPARQL IRIREF: \u0000-\u0020, <, >, ", {, }, |, ^, `, and unescaped \).
      // Single quotes (') are valid inside IRIREF (e.g., <http://example.org/o'brien>).
      // Comparison operators such as `(< ?x 5)` and `(<= ?x 5)` stay ordinary tokens.
      afterOpenParen = false;
      const next = i + 1 < n ? src[i + 1] : '';
      const isDisallowedIriChar = (c: string): boolean =>
        c <= ' ' ||
        c === '<' ||
        c === '"' ||
        c === '{' ||
        c === '}' ||
        c === '|' ||
        c === '^' ||
        c === '`';
      const invalidStart =
        !next || next === '=' || next === '(' || next === ')' || isDisallowedIriChar(next);
      if (!invalidStart) {
        let j = i + 1;
        let validIri = false;
        while (j < n) {
          const c = src[j];
          if (c === '>') {
            validIri = true;
            j++;
            break;
          }
          if (isDisallowedIriChar(c)) {
            break;
          }
          if (c === '\\') {
            if (j + 1 >= n) break;
            j += 2;
          } else {
            j++;
          }
        }
        if (validIri) {
          i = j;
          continue;
        }
      }
      i += next === '=' ? 2 : 1;
      continue;
    }
    if (ch === '"' || ch === "'") {
      // Skip single-quoted or triple-quoted string literal
      afterOpenParen = false;
      const triple = src[i + 1] === ch && src[i + 2] === ch;
      i += triple ? 3 : 1;
      while (i < n) {
        if (src[i] === '\\' && i + 1 < n) {
          i += 2;
          continue;
        }
        if (triple) {
          if (src[i] === ch && src[i + 1] === ch && src[i + 2] === ch) {
            i += 3;
            break;
          }
          i++;
        } else {
          if (src[i] === ch) {
            i++;
            break;
          }
          i++;
        }
      }
      continue;
    }

    // Bare token (operator keyword, variable, prefixed name, numeric literal, etc.)
    const start = i;
    while (
      i < n &&
      src[i] !== ' ' &&
      src[i] !== '\t' &&
      src[i] !== '\n' &&
      src[i] !== '\r' &&
      src[i] !== '(' &&
      src[i] !== ')' &&
      src[i] !== '"' &&
      src[i] !== "'" &&
      src[i] !== '<' &&
      src[i] !== '#'
    ) {
      i++;
    }
    if (afterOpenParen) {
      const token = src.slice(start, i);
      if (token.toLowerCase() === 'union') count++;
      afterOpenParen = false;
    }
  }

  return count;
}

function countUnionsInAlgebraObject(node: unknown): number {
  if (!node || typeof node !== 'object') return 0;
  if (Array.isArray(node)) {
    let sum = 0;
    for (const item of node) sum += countUnionsInAlgebraObject(item);
    return sum;
  }
  let count = 0;
  for (const [k, v] of Object.entries(node as Record<string, unknown>)) {
    if (
      (k === 'op' || k === 'type' || k === 'kind') &&
      typeof v === 'string' &&
      v.trim().toLowerCase() === 'union'
    ) {
      count += 1;
    } else if (v && typeof v === 'object') {
      count += countUnionsInAlgebraObject(v);
    }
  }
  return count;
}

export function countUnionsInAlgebra(algebra: unknown): number {
  if (typeof algebra === 'string') return countUnionsInSse(algebra);
  return countUnionsInAlgebraObject(algebra);
}

function walkPlanNodes(
  node: PlanNode | CursorPlan | null | undefined,
  visit: (n: PlanNode) => void,
) {
  if (!node || typeof node !== 'object') return;
  if ('operator' in node && typeof node.operator === 'string') {
    const pn = node as PlanNode;
    visit(pn);
    if (Array.isArray(pn.children)) {
      for (const child of pn.children) walkPlanNodes(child, visit);
    }
  } else if ('operator' in node && node.operator && typeof node.operator === 'object') {
    const cp = node as CursorPlan;
    visit(cp.operator);
    if (Array.isArray(cp.children)) {
      for (const child of cp.children) walkPlanNodes(child, visit);
    }
  }
}

export function extractQlRewriteInfo(input: {
  explain?: ExplainResult | null;
  plan?: PlanNode | CursorPlan | null;
  derivation?: Derivation | null;
  owlQl?: OwlQlStatus | null;
  profile?: string | null;
  /** Active query reasoning mode (`false` / `'false'` / `'off'` suppresses rewrite attribution). */
  reasoning?: boolean | string | null;
}): QlRewriteSummary {
  const algebra = input.explain?.algebra;
  const unionCount = countUnionsInAlgebra(algebra);
  const algebraText =
    algebra == null
      ? null
      : typeof algebra === 'string'
        ? algebra
        : JSON.stringify(algebra, null, 2);

  const reasoningOff =
    input.reasoning === false ||
    (typeof input.reasoning === 'string' &&
      (input.reasoning.toLowerCase() === 'false' || input.reasoning.toLowerCase() === 'off'));

  if (reasoningOff) {
    return {
      hasReasoningOps: false,
      isQlRewrite: false,
      operators: [],
      totalBranches: 0,
      unionCount,
      derivation: null,
      owlQl: null,
      algebraText,
    };
  }

  const operators: RewriteOperatorInfo[] = [];
  let totalBranches = 0;
  let sawRewrite = false;
  let sawQlReasonOp = false;
  let seq = 0;

  const targetPlan = input.explain?.plan ?? input.plan ?? null;
  walkPlanNodes(targetPlan, (n) => {
    const opLower = n.operator.toLowerCase();
    const isRewrite = opLower.includes('rewrite');
    const isReason = opLower === 'reason' || opLower === 'derive' || isRewrite;
    if (!isReason) return;
    if (isRewrite) sawRewrite = true;
    if (/\bowl[- ]?ql\b/i.test(n.description ?? '')) sawQlReasonOp = true;
    const c = (n.counters ?? {}) as Record<string, unknown>;
    const num = (key: string) => (typeof c[key] === 'number' ? (c[key] as number) : null);
    const branches = num('branches') ?? num('rewrites') ?? num('unions');
    if (branches != null) totalBranches += branches;
    operators.push({
      id: n.id ?? `op-${++seq}`,
      op: n.operator,
      description: n.description ?? '',
      branches,
      derived: num('derived'),
      tables: num('tables'),
      cached: num('cached'),
      timeMs: typeof n.timeMs === 'number' ? n.timeMs : null,
    });
  });

  const hasExecutionReasoning = operators.length > 0 || input.derivation != null;
  const isQlProfile = input.profile === 'owl-ql';
  // Dataset-level `owlQl` coverage metadata alone never claims a query was QL-rewritten:
  // require an actual Rewrite/Reason/Derive plan operator or a Sparkles-Reasoning derivation header.
  const isQlRewrite = sawRewrite || sawQlReasonOp || (hasExecutionReasoning && isQlProfile);
  const hasReasoningOps = hasExecutionReasoning || isQlRewrite;

  return {
    hasReasoningOps,
    isQlRewrite,
    operators,
    totalBranches: totalBranches || (isQlRewrite && unionCount > 0 ? unionCount + 1 : 0),
    unionCount,
    derivation: input.derivation ?? null,
    owlQl: hasReasoningOps ? (input.owlQl ?? null) : null,
    algebraText,
  };
}

// --- Live SPARQL Reasoning Mode Comparison --------------------------------------------

export type ReasoningRunSnapshot = {
  truth?: boolean;
  /** Present only for a prefix. Null denotes an unknown total. */
  prefixTotal?: number | null;
  mode: string;
  profile: string;
  label: string;
  rows: number;
  elapsedMs: number;
};

export type ReasoningComparison = {
  baseline: ReasoningRunSnapshot;
  current: ReasoningRunSnapshot;
  rowDelta: number | null;
  rowDeltaPct: number | null;
  latencyDeltaMs: number;
  latencyRatio: number | null;
};

export type ReasoningSnapshotScope = {
  tabId: string;
  dataset: string;
  branch: string | null;
  /** Commit number or `at` revision selector identifying the exact data revision read. */
  revision: string;
  queryText: string;
  /** Row limit (`send`) used for the query so different caps are never compared. */
  limit: number;
  execution?: string;
  graphScope?: string;
  datasetId?: string;
};

export type ReasoningSnapshotEntry = {
  scopeKey: string;
  off?: ReasoningRunSnapshot;
  last?: ReasoningRunSnapshot;
};

export function reasoningSnapshotKey(scope: ReasoningSnapshotScope): string {
  return JSON.stringify([
    scope.tabId,
    scope.dataset,
    scope.branch ?? '',
    scope.revision,
    scope.queryText,
    scope.limit,
    scope.execution,
    scope.graphScope,
    scope.datasetId,
  ]);
}

export function snapshotRevisionOf(
  result: Pick<SparklesResult, 'meta' | 'at'> | null | undefined,
  fallbackAt?: string | null,
): string {
  if (result?.meta?.commit != null) return `commit:${result.meta.commit}`;
  if (result?.at?.commit != null) return `commit:${result.at.commit}`;
  if (result?.at?.selector) return `at:${result.at.selector}`;
  const trimmed = fallbackAt?.trim();
  return trimmed ? `at:${trimmed}` : 'head';
}

export function upsertReasoningSnapshot(
  store: Readonly<Record<string, ReasoningSnapshotEntry>>,
  scope: ReasoningSnapshotScope,
  isOff: boolean,
  snapshot: ReasoningRunSnapshot,
): Record<string, ReasoningSnapshotEntry> {
  const scopeKey = reasoningSnapshotKey(scope);
  const prev = store[scope.tabId];
  const sameScope = prev?.scopeKey === scopeKey;
  return {
    ...store,
    [scope.tabId]: isOff
      ? { scopeKey, off: snapshot, last: sameScope ? prev.last : undefined }
      : { scopeKey, off: sameScope ? prev.off : undefined, last: snapshot },
  };
}

export function lookupReasoningComparison(
  store: Readonly<Record<string, ReasoningSnapshotEntry>>,
  scope: ReasoningSnapshotScope,
): ReasoningComparison | null {
  const entry = store[scope.tabId];
  if (!entry?.off || !entry.last) return null;
  if (entry.scopeKey !== reasoningSnapshotKey(scope)) return null;
  return compareReasoningRuns(entry.off, entry.last);
}

export function compareReasoningRuns(
  baseline: ReasoningRunSnapshot,
  current: ReasoningRunSnapshot,
): ReasoningComparison {
  const exact = (s: ReasoningRunSnapshot) => s.truth === undefined && s.prefixTotal === undefined;
  const rowDelta = exact(current) && exact(baseline) ? current.rows - baseline.rows : null;
  const rowDeltaPct =
    rowDelta !== null && baseline.rows > 0 ? (rowDelta / baseline.rows) * 100 : null;
  const latencyDeltaMs = current.elapsedMs - baseline.elapsedMs;
  const latencyRatio = baseline.elapsedMs > 0 ? current.elapsedMs / baseline.elapsedMs : null;
  return {
    baseline,
    current,
    rowDelta,
    rowDeltaPct,
    latencyDeltaMs,
    latencyRatio,
  };
}

// --- owl:sameAs Cluster Folding -------------------------------------------------------

export type SameAsClusterInfo = {
  id: string;
  representative: string;
  members: string[];
  memberLabels: Record<string, string>;
  internalEdges: GEdge[];
};

export type SameAsClusterResult = {
  nodes: GNode[];
  edges: GEdge[];
  clusters: SameAsClusterInfo[];
  sameAsEdgeCount: number;
};

export function isSameAsPredicate(edge: Pick<GEdge, 'label' | 'title' | 'triple'>): boolean {
  const predTerm = edge.triple?.[1];
  if (predTerm) {
    return predTerm.type === 'uri' && predTerm.value === OWL_SAME_AS;
  }
  const title = edge.title?.trim();
  if (title) {
    const bare = title.startsWith('<') && title.endsWith('>') ? title.slice(1, -1) : title;
    if (bare === OWL_SAME_AS) return true;
    // When `title` carries another full IRI, do not fall back to display-label matching.
    if (/^[a-z][a-z0-9+.-]*:/i.test(bare)) return false;
  }
  const lbl = edge.label.trim();
  return lbl === OWL_SAME_AS || lbl === `<${OWL_SAME_AS}>` || lbl === 'owl:sameAs';
}

/**
 * Identify `owl:sameAs` edges and optionally fold connected equivalence components of
 * size >= 2 into representative cluster nodes.
 */
export function processSameAsGraph(
  nodes: readonly GNode[],
  edges: readonly GEdge[],
  collapse: boolean,
): SameAsClusterResult {
  const sameAsEdges: GEdge[] = [];
  const nodeById = new Map<string, GNode>();
  for (const n of nodes) nodeById.set(n.id, n);

  const adj = new Map<string, Set<string>>();
  for (const e of edges) {
    if (!isSameAsPredicate(e)) continue;
    sameAsEdges.push(e);
    if (e.source === e.target) continue;
    if (!adj.has(e.source)) adj.set(e.source, new Set());
    if (!adj.has(e.target)) adj.set(e.target, new Set());
    adj.get(e.source)!.add(e.target);
    adj.get(e.target)!.add(e.source);
  }

  // Find connected components over sameAs edges
  const visited = new Set<string>();
  const clusters: SameAsClusterInfo[] = [];
  const memberToCluster = new Map<string, SameAsClusterInfo>();

  for (const start of [...adj.keys()].sort()) {
    if (visited.has(start)) continue;
    const comp: string[] = [];
    const queue = [start];
    visited.add(start);
    for (let head = 0; head < queue.length; head++) {
      const cur = queue[head];
      comp.push(cur);
      for (const next of adj.get(cur) ?? []) {
        if (!visited.has(next)) {
          visited.add(next);
          queue.push(next);
        }
      }
    }
    if (comp.length < 2) continue;
    comp.sort();
    // Pick focused node if present, else deterministic first member
    const representative = comp.find((id) => nodeById.get(id)?.focus) ?? comp[0];
    const compSet = new Set(comp);
    const memberLabels: Record<string, string> = {};
    for (const m of comp) memberLabels[m] = nodeById.get(m)?.label ?? m;
    const internalEdges = sameAsEdges.filter((e) => compSet.has(e.source) && compSet.has(e.target));
    const info: SameAsClusterInfo = {
      id: `sameas:${representative}`,
      representative,
      members: comp,
      memberLabels,
      internalEdges,
    };
    clusters.push(info);
    for (const m of comp) memberToCluster.set(m, info);
  }

  if (!collapse || !clusters.length) {
    const taggedEdges = edges.map((e) => (isSameAsPredicate(e) ? { ...e, isSameAs: true } : e));
    return {
      nodes: [...nodes],
      edges: taggedEdges,
      clusters,
      sameAsEdgeCount: sameAsEdges.length,
    };
  }

  // Fold clusters into representative nodes
  const outNodes: GNode[] = [];
  const emittedCluster = new Set<string>();
  for (const n of nodes) {
    const cl = memberToCluster.get(n.id);
    if (!cl) {
      outNodes.push(n);
      continue;
    }
    if (emittedCluster.has(cl.id)) continue;
    emittedCluster.add(cl.id);
    const repNode = nodeById.get(cl.representative) ?? n;
    outNodes.push({
      ...repNode,
      id: cl.representative,
      label: `${repNode.label} (≡ ${cl.members.length})`,
      title: `owl:sameAs cluster (${cl.members.length} equivalent IRIs): ${cl.members.join(', ')}`,
      sameAsCount: cl.members.length,
      sameAsMembers: cl.members,
      focus: cl.members.some((m) => nodeById.get(m)?.focus),
      expanded: cl.members.some((m) => nodeById.get(m)?.expanded),
    });
  }

  const outEdges: GEdge[] = [];
  const seenEdge = new Set<string>();
  for (const e of edges) {
    const sCl = memberToCluster.get(e.source);
    const tCl = memberToCluster.get(e.target);
    if (isSameAsPredicate(e) && sCl && tCl && sCl.id === tCl.id) {
      // Internal sameAs edge folded inside cluster
      continue;
    }
    const source = sCl ? sCl.representative : e.source;
    const target = tCl ? tCl.representative : e.target;
    const dedupeKey = `${source}\0${e.label}\0${target}`;
    if (seenEdge.has(dedupeKey)) continue;
    seenEdge.add(dedupeKey);
    const remapped = source !== e.source || target !== e.target;
    outEdges.push({
      ...e,
      id: remapped ? `sameas-folded:${e.id}:${source}->${target}` : e.id,
      source,
      target,
      isSameAs: isSameAsPredicate(e),
    });
  }

  return {
    nodes: outNodes,
    edges: outEdges,
    clusters,
    sameAsEdgeCount: sameAsEdges.length,
  };
}

// --- Completeness Badge & Stage Telemetry ---------------------------------------------

export type CompletenessBadge = {
  label: string;
  tone: 'ok' | 'warn' | 'danger' | 'info';
  detail: string;
};

export type StageTiming = {
  key: string;
  label: string;
  ms: number;
  pct: number;
  color: string;
};

export type ClassificationTelemetry = {
  totalMs: number;
  stages: StageTiming[];
  completeness: CompletenessBadge;
  tier: string;
  incremental: boolean;
  contexts: number | null;
  conclusions: number | null;
  threads: number | null;
  estimatedBytes: number | null;
};

export function classificationCompleteness(
  c: Pick<
    Classification,
    | 'complete'
    | 'completeForTaken'
    | 'partial'
    | 'consistent'
    | 'consistency'
    | 'excludedCount'
    | 'incompleteCount'
  >,
): CompletenessBadge {
  const consistency = c.consistency ?? (c.consistent ? 'consistent' : 'inconsistent');
  if (consistency === 'inconsistent') {
    return {
      label: 'Inconsistent',
      tone: 'danger',
      detail: 'The ontology is inconsistent; every class is unsatisfiable.',
    };
  }
  if (c.partial || (c.incompleteCount ?? 0) > 0) {
    return {
      label: 'Partial / Budget Cap',
      tone: 'warn',
      detail: `${c.incompleteCount ?? 0} class(es) remained open when the classification budget or deadline was reached.`,
    };
  }
  if (c.complete) {
    return {
      label: 'Sound & Complete',
      tone: 'ok',
      detail: 'All ontology axioms were classified completely with no excluded constructs.',
    };
  }
  if (c.completeForTaken && (c.excludedCount ?? 0) > 0) {
    return {
      label: 'Profile Subset',
      tone: 'info',
      detail: `Sound and complete for the supported subset; ${c.excludedCount} axiom(s) outside the tier were excluded.`,
    };
  }
  return {
    label: 'Partial / Budget Cap',
    tone: 'warn',
    detail: 'Classification did not cover every axiom in the ontology.',
  };
}

export function buildClassificationTelemetry(c: Classification): ClassificationTelemetry {
  const s = c.stats;
  const rawStages = [
    { key: 'index', label: 'Index', ms: s.indexMs ?? 0, color: 'var(--iri)' },
    { key: 'saturation', label: 'Saturation', ms: s.saturationMs ?? 0, color: 'var(--spark)' },
    { key: 'taxonomy', label: 'Taxonomy', ms: s.taxonomyMs ?? 0, color: 'var(--ok)' },
    { key: 'coverage', label: 'Coverage', ms: s.coverageMs ?? 0, color: 'var(--bnode)' },
  ].filter((st) => st.ms > 0);

  const totalMs = rawStages.reduce((acc, st) => acc + st.ms, 0);
  const denom = totalMs > 0 ? totalMs : 1;
  const stages: StageTiming[] = rawStages.map((st) => ({
    ...st,
    pct: (st.ms / denom) * 100,
  }));

  return {
    totalMs,
    stages,
    completeness: classificationCompleteness(c),
    tier: (c.tier ?? 'el').toUpperCase(),
    incremental: !!s.incremental,
    contexts: s.contexts ?? null,
    conclusions: s.conclusions ?? null,
    threads: s.threads ?? null,
    estimatedBytes: s.estimatedBytes ?? null,
  };
}

export function materializationCompleteness(
  status: Pick<ReasoningStatus, 'profile' | 'stale' | 'warnings' | 'run'>,
): CompletenessBadge {
  const hasCapWarning = status.warnings.some((w) =>
    /limit|cap|budget|truncat|partial|exceeded|max/i.test(w),
  );
  if (hasCapWarning) {
    return {
      label: 'Partial / Budget Cap',
      tone: 'warn',
      detail: status.warnings.join('; '),
    };
  }
  if (status.stale === true) {
    return {
      label: 'Stale Closure',
      tone: 'warn',
      detail: 'The data changed after the last materialization run.',
    };
  }
  if (status.warnings.length > 0) {
    return {
      label: 'Complete with Warnings',
      tone: 'warn',
      detail: status.warnings.join('; '),
    };
  }
  return {
    label: 'Sound & Complete',
    tone: 'ok',
    detail: `Materialized closure is up to date for profile ${status.profile}.`,
  };
}
