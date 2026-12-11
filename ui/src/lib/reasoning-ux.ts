// Pure reasoning UX helpers: asserted/inferred/diff hierarchy merging, root-cause
// unsatisfiability clustering, QL rewrite extraction, reasoning mode comparisons,
// owl:sameAs cluster folding, and completeness/stage telemetry.
import type {
  CursorPlan,
  Derivation,
  ExplainResult,
  OwlQlStatus,
  PlanNode,
  ReasoningStatus,
} from './api';
import type { Classification, TaxonomyNode } from './ontology';
import { OWL_NOTHING, OWL_THING } from './ontology';
import type { GEdge, GNode } from './components/GraphView.svelte';

export const OWL_SAME_AS = 'http://www.w3.org/2002/07/owl#sameAs';
export const RDFS_SUBCLASS_OF = 'http://www.w3.org/2000/01/rdf-schema#subClassOf';
export const OWL_EQUIVALENT_CLASS = 'http://www.w3.org/2002/07/owl#equivalentClass';
export const OWL_DISJOINT_WITH = 'http://www.w3.org/2002/07/owl#disjointWith';

export type HierarchyViewMode = 'asserted' | 'inferred' | 'diff';
export type HierarchyEdgeOrigin = 'asserted' | 'inferred' | 'redundant';
export type UnsatRole = 'root' | 'downstream';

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
  roots: RootUnsatEntry[];
  downstream: DownstreamUnsatEntry[];
  /** Fast lookup from any unsatisfiable class IRI to its role. */
  roleOf: Map<string, UnsatRole>;
  /** Fast lookup from downstream class IRI to its root cause IRIs. */
  causesOf: Map<string, string[]>;
};

/**
 * Partition unsatisfiable classes into Root Unsatisfiable causes vs Downstream / Propagated
 * unsatisfiable classes using Tarjan SCC condensation over the asserted superclass/dependency
 * subgraph restricted to the unsatisfiable set.
 *
 * A class (or cycle of classes) in `unsatisfiable` that has no asserted superclass or
 * dependency in another unsatisfiable component is a root cause. Any unsatisfiable class
 * that reaches a root cause via asserted subsumption edges is downstream/propagated.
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
    return { total: 0, roots: [], downstream: [], roleOf, causesOf };
  }

  // Build adjacency: class -> unsatisfiable asserted parents (excluding self-loops).
  const parentsInUnsat = new Map<string, string[]>();
  for (const c of unique) {
    const ps = (assertedParents.get(c) ?? []).filter((p) => p !== c && unsatSet.has(p));
    parentsInUnsat.set(c, [...new Set(ps)].sort());
  }

  // Tarjan's SCC on (unique, parentsInUnsat)
  let nextIndex = 0;
  const indices = new Map<string, number>();
  const lowlink = new Map<string, number>();
  const onStack = new Set<string>();
  const stack: string[] = [];
  const sccs: string[][] = [];
  const sccOf = new Map<string, number>();

  function strongConnect(v: string) {
    indices.set(v, nextIndex);
    lowlink.set(v, nextIndex);
    nextIndex++;
    stack.push(v);
    onStack.add(v);

    for (const w of parentsInUnsat.get(v) ?? []) {
      if (!indices.has(w)) {
        strongConnect(w);
        lowlink.set(v, Math.min(lowlink.get(v)!, lowlink.get(w)!));
      } else if (onStack.has(w)) {
        lowlink.set(v, Math.min(lowlink.get(v)!, indices.get(w)!));
      }
    }

    if (lowlink.get(v) === indices.get(v)) {
      const comp: string[] = [];
      for (;;) {
        const w = stack.pop()!;
        onStack.delete(w);
        comp.push(w);
        if (w === v) break;
      }
      comp.sort();
      const id = sccs.length;
      sccs.push(comp);
      for (const m of comp) sccOf.set(m, id);
    }
  }

  for (const c of unique) {
    if (!indices.has(c)) strongConnect(c);
  }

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

  // Memoized reachable root SCCs for every SCC.
  const reachableRoots = new Map<number, Set<number>>();
  function getReachableRoots(cid: number): Set<number> {
    const cached = reachableRoots.get(cid);
    if (cached) return cached;
    const out = new Set<number>();
    if (rootSccIds.has(cid)) {
      out.add(cid);
    } else {
      for (const pid of compParents[cid]) {
        for (const r of getReachableRoots(pid)) out.add(r);
      }
    }
    reachableRoots.set(cid, out);
    return out;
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

  // BFS shortest path from a downstream class to the nearest root class.
  function shortestChainToRoot(start: string): string[] {
    const queue: string[][] = [[start]];
    const seen = new Set<string>([start]);
    while (queue.length) {
      const path = queue.shift()!;
      const cur = path[path.length - 1];
      if (rootMemberSet.has(cur) && path.length > 1) return path;
      for (const p of parentsInUnsat.get(cur) ?? []) {
        if (seen.has(p)) continue;
        seen.add(p);
        queue.push([...path, p]);
      }
    }
    return [start];
  }

  const downstream: DownstreamUnsatEntry[] = [];
  for (const c of unique) {
    const cid = sccOf.get(c)!;
    if (rootSccIds.has(cid)) continue;
    roleOf.set(c, 'downstream');
    const causedBy = [...getReachableRoots(cid)].map((rid) => rootRepByScc.get(rid)!).sort();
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

  downstream.sort((a, b) => a.chain.length - b.chain.length || a.iri.localeCompare(b.iri));

  return {
    total: unique.length,
    roots,
    downstream,
    roleOf,
    causesOf,
  };
}

// --- Asserted / Inferred / Diff Hierarchy Merger --------------------------------------

export type ClassDiffMeta = {
  iri: string;
  assertedParents: string[];
  inferredParents: string[];
  /** Direct inferred parents not present in assertedParents. */
  newParents: string[];
  /** Asserted parents not kept as direct inferred parents (e.g., superseded or redundant). */
  supersededParents: string[];
  /** Other classes in the same inferred equivalence class. */
  equivalents: string[];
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
  classification: Pick<Classification, 'nodes' | 'unsatisfiable' | 'incomplete'> | null;
  disjoints?: ReadonlyMap<string, readonly string[]>;
}): MergedHierarchy {
  const { mode, assertedParents, classification, disjoints } = input;
  const incompleteSet = new Set(classification?.incomplete ?? []);
  const unsatList = classification?.unsatisfiable ?? [];
  const unsatSet = new Set(unsatList.filter((c) => c !== OWL_NOTHING));
  const unsatReport = clusterUnsatisfiableClasses(unsatList, assertedParents);

  // Extract inferred direct parents and equivalences per class from taxonomy nodes.
  const inferredParentsMap = new Map<string, Set<string>>();
  const equivalentsMap = new Map<string, string[]>();
  const nodeById = new Map<number, TaxonomyNode>();
  let equivalentGroups = 0;

  if (classification) {
    for (const n of classification.nodes) nodeById.set(n.node, n);
    for (const n of classification.nodes) {
      const named = n.classes.filter((c) => c !== OWL_THING && c !== OWL_NOTHING);
      if (named.length > 1 && !n.classes.includes(OWL_NOTHING)) equivalentGroups++;
      for (const c of named) {
        const eq = named.filter((other) => other !== c);
        if (eq.length && !n.classes.includes(OWL_NOTHING)) {
          equivalentsMap.set(c, eq);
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
  const edgeOrigin = new Map<string, HierarchyEdgeOrigin>();
  const hasParent = new Set<string>();
  let newInferredEdges = 0;
  let redundantAssertedEdges = 0;

  const addEdge = (parent: string, child: string, origin: HierarchyEdgeOrigin) => {
    if (parent === child) return;
    const set = children.get(parent) ?? new Set<string>();
    set.add(child);
    children.set(parent, set);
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

    const newParents = iParents.filter((p) => !aSet.has(p));
    const supersededParents = classification ? aParents.filter((p) => !iSet.has(p)) : [];

    newInferredEdges += newParents.length;
    redundantAssertedEdges += supersededParents.length;

    meta.set(c, {
      iri: c,
      assertedParents: aParents,
      inferredParents: iParents,
      newParents,
      supersededParents,
      equivalents: equivalentsMap.get(c) ?? [],
      disjoints: [...new Set((disjoints?.get(c) ?? []).filter((d) => d !== c))].sort(),
      unsatisfiable: unsatSet.has(c),
      unsatRole: unsatReport.roleOf.get(c) ?? null,
      open: incompleteSet.has(c),
    });

    if (mode === 'asserted' || !classification) {
      for (const p of aParents) addEdge(p, c, 'asserted');
    } else if (mode === 'inferred') {
      for (const p of iParents) {
        addEdge(p, c, aSet.has(p) ? 'asserted' : 'inferred');
      }
    } else {
      // diff mode: keep asserted edges (marking superseded ones) AND overlay newly inferred edges
      for (const p of aParents) {
        addEdge(p, c, iSet.has(p) ? 'asserted' : 'redundant');
      }
      for (const p of newParents) {
        addEdge(p, c, 'inferred');
      }
    }
  }

  // Roots: classes with no parent in the active mode (unsatisfiable classes with no parent stay visible as roots)
  const roots: string[] = [];
  for (const c of [...allClasses].sort()) {
    if (!hasParent.has(c)) {
      roots.push(c);
      edgeOrigin.set(edgeKey(null, c), 'asserted');
    }
  }
  // If a cycle left every node with a parent, promote deterministic cycle seeds to roots
  if (!roots.length && allClasses.size > 0) {
    const sorted = [...allClasses].sort();
    roots.push(sorted[0]);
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
): { text: string | null; tone: 'warn' | 'danger' | null } {
  if (!m) return { text: null, tone: null };
  const parts: string[] = [];
  let tone: 'warn' | 'danger' | null = null;

  if (m.unsatisfiable) {
    parts.push(m.unsatRole === 'root' ? 'Unsat root' : 'Unsat');
    tone = m.unsatRole === 'root' ? 'danger' : 'warn';
  }
  if (mode !== 'asserted' && m.newParents.length > 0) {
    parts.push(`+${m.newParents.length} inferred`);
    if (!tone) tone = 'warn';
  }
  if (m.equivalents.length > 0) {
    parts.push(`≡ ${m.equivalents.length + 1}`);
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

function countUnionsInAlgebra(algebra: unknown): number {
  if (typeof algebra === 'string') {
    const matches = algebra.match(/\b(union|Union)\b/g);
    return matches ? matches.length : 0;
  }
  if (!algebra || typeof algebra !== 'object') return 0;
  if (Array.isArray(algebra)) {
    return algebra.reduce((acc, item) => acc + countUnionsInAlgebra(item), 0);
  }
  let count = 0;
  for (const [k, v] of Object.entries(algebra as Record<string, unknown>)) {
    if ((k === 'op' || k === 'type' || k === 'kind') && typeof v === 'string' && /union/i.test(v)) {
      count += 1;
    }
    count += countUnionsInAlgebra(v);
  }
  return count;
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
}): QlRewriteSummary {
  const operators: RewriteOperatorInfo[] = [];
  let totalBranches = 0;
  let sawRewrite = false;
  let seq = 0;

  const targetPlan = input.explain?.plan ?? input.plan ?? null;
  walkPlanNodes(targetPlan, (n) => {
    const opLower = n.operator.toLowerCase();
    const isRewrite = opLower.includes('rewrite');
    const isReason = opLower === 'reason' || opLower === 'derive' || isRewrite;
    if (!isReason) return;
    if (isRewrite) sawRewrite = true;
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

  const algebra = input.explain?.algebra;
  const unionCount = countUnionsInAlgebra(algebra);
  const algebraText =
    algebra == null
      ? null
      : typeof algebra === 'string'
        ? algebra
        : JSON.stringify(algebra, null, 2);

  const isQlProfile = input.profile === 'owl-ql';
  const isQlRewrite = sawRewrite || isQlProfile || input.owlQl != null;
  const hasReasoningOps = operators.length > 0 || input.derivation != null || isQlRewrite;

  return {
    hasReasoningOps,
    isQlRewrite,
    operators,
    totalBranches: totalBranches || (isQlRewrite && unionCount > 0 ? unionCount + 1 : 0),
    unionCount,
    derivation: input.derivation ?? null,
    owlQl: input.owlQl ?? null,
    algebraText,
  };
}

// --- Live SPARQL Reasoning Mode Comparison --------------------------------------------

export type ReasoningRunSnapshot = {
  mode: string;
  profile: string;
  label: string;
  rows: number;
  elapsedMs: number;
};

export type ReasoningComparison = {
  baseline: ReasoningRunSnapshot;
  current: ReasoningRunSnapshot;
  rowDelta: number;
  rowDeltaPct: number | null;
  latencyDeltaMs: number;
  latencyRatio: number | null;
};

export function compareReasoningRuns(
  baseline: ReasoningRunSnapshot,
  current: ReasoningRunSnapshot,
): ReasoningComparison {
  const rowDelta = current.rows - baseline.rows;
  const rowDeltaPct = baseline.rows > 0 ? (rowDelta / baseline.rows) * 100 : null;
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
  if (predTerm && predTerm.type === 'uri' && predTerm.value === OWL_SAME_AS) return true;
  if (edge.title && edge.title.includes(OWL_SAME_AS)) return true;
  const lbl = edge.label.trim().toLowerCase();
  return lbl === 'owl:sameas' || lbl === 'sameas';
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
    while (queue.length) {
      const cur = queue.shift()!;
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
    const extra = cl.members.length - 1;
    outNodes.push({
      ...repNode,
      id: cl.representative,
      label: `${repNode.label} (≡ ${cl.members.length})`,
      title: `owl:sameAs cluster (${cl.members.length} equivalent IRIs): ${cl.members.join(', ')}`,
      sameAsCount: cl.members.length,
      sameAsMembers: cl.members,
      focus: cl.members.some((m) => nodeById.get(m)?.focus),
      expanded: cl.members.some((m) => nodeById.get(m)?.expanded),
      ...(extra > 0 ? {} : {}),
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
    outEdges.push({
      ...e,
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
