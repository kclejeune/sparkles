// Pure TypeScript layered DAG builder, layout engine, path highlighter, and Mermaid
// exporter for Sparkles inference proofs (--why / --why-not) and EL/DL minimal justifications.
// Zero external dependencies.

import type { SupportFact, Term } from './api';
import {
  manchesterParts,
  namer,
  plainParts,
  proofNamer,
  rawParts,
  type Namer,
  type Part,
  type ProofSyntax,
} from './proof-text';
import { displayIri, toSparql, type PrefixMap } from './rdf';
import { humanLiteral } from './term-format';
import { ruleGloss, type Derivation, type WhyTriple } from './why';

export type FlowNodeKind =
  | 'asserted'
  | 'missing'
  | 'axiom'
  | 'rule'
  | 'builtin'
  | 'derived'
  | 'conclusion'
  | 'hypothetical'
  | 'ref'
  | 'shared'
  | 'unexplained'
  | 'tbox'
  | 'abox'
  | 'finding'
  | 'warning';

export type FlowNotice = {
  level: 'warning' | 'error' | 'info';
  text: string;
};

export type DerivationFlowOptions = {
  missingLabel?: string;
  /** Mark this flow as hypothetical (e.g. --why-not); never renders ✓ conclusion. */
  hypothetical?: boolean;
  /** Optional heading / Mermaid subgraph title (e.g. "Hypothesis 1: 1 missing fact"). */
  heading?: string;
  /** All trees from the same explanation answer so cross-tree shared IDs resolve cleanly. */
  sharedTrees?: Derivation[];
  /** Explicit metadata notices to preserve in Mermaid export. */
  notices?: FlowNotice[];
  stale?: boolean | null;
  staleMessage?: string | null;
  partial?: boolean;
  partialReason?: string;
  readAtHead?: boolean;
  incompleteSearch?: boolean;
  inconsistent?: boolean | null;
  consistencyComplete?: boolean;
  more?: boolean;
};

export type FlowNode = {
  id: string;
  kind: FlowNodeKind;
  /** Primary display text, respecting the active syntax (Plain / Manchester / Raw RDF). */
  label: string;
  /** Compact tag above or beside the label (e.g. "asserted · default", "? missing", "TBox", rule ID). */
  badge: string;
  /** Optional tooltip / full detail text. */
  title: string;
  /** Optional IRI to open when clicking or activating an entity node. */
  iri?: string;
  /** Whether the node should render with a dashed outline (missing / ref / unexplained). */
  dashed?: boolean;
};

export type FlowEdge = {
  id: string;
  from: string;
  to: string;
  dashed?: boolean;
};

export type FlowGraph = {
  nodes: FlowNode[];
  edges: FlowEdge[];
  summary: string;
  /** Optional subgraph heading for Mermaid export (always set for hypothetical proofs). */
  subgraphTitle?: string;
  /** Warning/status metadata preserved in Mermaid export (inconsistency, incomplete, stale, partial). */
  notices?: FlowNotice[];
};

export type PositionedNode = FlowNode & {
  layer: number;
  x: number;
  y: number;
  width: number;
  height: number;
  /** Badge text bounded to fit inside the SVG node box; full text stays in `badge`/`title`. */
  badgeText: string;
  lines: string[];
  pill: boolean;
};

export type PositionedEdge = FlowEdge & {
  path: string;
};

export type FlowLayout = {
  width: number;
  height: number;
  nodes: PositionedNode[];
  edges: PositionedEdge[];
};

function partsToText(parts: Part[]): string {
  return parts
    .map((p) =>
      typeof p === 'string'
        ? p
        : p.text || (p.term.type === 'literal' ? humanLiteral(p.term, {}).text : toSparql(p.term)),
    )
    .join('');
}

export function formatFactText(
  triple: WhyTriple,
  syntax: ProofSyntax,
  name: Namer,
  prefixes: PrefixMap,
): string {
  if (syntax === 'raw') return partsToText(rawParts(triple));
  if (syntax === 'manchester') return partsToText(manchesterParts(triple, prefixes));
  return partsToText(plainParts(triple, name, prefixes));
}

function formatNodeFact(
  d: Derivation,
  syntax: ProofSyntax,
  name: Namer,
  prefixes: PrefixMap,
): string {
  if (d.relation) {
    const args = d.relation.args
      .map((a) =>
        a.type === 'uri' && syntax !== 'raw' ? displayIri(a.value, prefixes) : toSparql(a),
      )
      .join(', ');
    return `${d.relation.name}(${args})`;
  }
  return formatFactText(d.triple, syntax, name, prefixes);
}

function graphBadge(graph: string | undefined, prefixes: PrefixMap): string {
  if (!graph) return 'asserted · RDFS schema';
  return graph === 'default'
    ? 'asserted · graph default'
    : `asserted · ${displayIri(graph, prefixes)}`;
}

function ruleTitle(rule: Derivation['rule']): { label: string; badge: string } {
  const id = rule?.name ?? 'a rule';
  const gloss = rule ? ruleGloss(rule.name) : '';
  const profile = rule?.profile ? `[${rule.profile}]` : '';
  if (gloss) {
    return {
      label: gloss,
      badge: `${id}${profile ? ` ${profile}` : ''}`,
    };
  }
  return {
    label: id,
    badge: profile || 'rule',
  };
}

function hasMissingNode(d: Derivation): boolean {
  if (d.kind === 'asserted' && d.missing) return true;
  return (d.premises ?? []).some(hasMissingNode);
}

function indexSharedDefinitions(trees: readonly Derivation[]): Map<number, Derivation> {
  const defs = new Map<number, Derivation>();
  const collect = (d: Derivation) => {
    if (!d.shared && !defs.has(d.id)) {
      defs.set(d.id, d);
    }
    for (const p of d.premises ?? []) collect(p);
  };
  for (const t of trees) collect(t);
  return defs;
}

function collectTriples(trees: readonly Derivation[]): WhyTriple[] {
  const out: WhyTriple[] = [];
  const collect = (d: Derivation) => {
    if (!d.relation) out.push(d.triple);
    for (const p of d.premises ?? []) collect(p);
  };
  for (const t of trees) collect(t);
  return out;
}

/** Build a directed acyclic proof flow graph from a derivation tree (`--why` or `--why-not`). */
export function buildDerivationFlow(
  tree: Derivation,
  syntax: ProofSyntax,
  prefixes: PrefixMap,
  missingOrOpts: string | DerivationFlowOptions = 'missing',
): FlowGraph {
  const opts: DerivationFlowOptions =
    typeof missingOrOpts === 'string' ? { missingLabel: missingOrOpts } : missingOrOpts;
  const missingLabel = opts.missingLabel ?? 'missing';
  const allTrees = opts.sharedTrees?.length ? opts.sharedTrees : [tree];
  const name =
    allTrees.length > 1 ? namer(collectTriples(allTrees), prefixes) : proofNamer(tree, prefixes);
  const definitionsById = indexSharedDefinitions(allTrees);
  const isHypothetical = opts.hypothetical ?? hasMissingNode(tree);

  const nodes: FlowNode[] = [];
  const edges: FlowEdge[] = [];
  const seenDerivationIds = new Map<number, string>();
  const expandingShared = new Set<number>();
  const edgeKeys = new Set<string>();
  let seq = 0;

  const nextId = (prefix: string) => `${prefix}${++seq}`;
  const addEdge = (from: string, to: string, dashed = false) => {
    const key = `${from}->${to}:${dashed ? 1 : 0}`;
    if (edgeKeys.has(key)) return;
    edgeKeys.add(key);
    edges.push({ id: `e${edges.length + 1}`, from, to, dashed });
  };

  function visit(d: Derivation, isRoot: boolean): string {
    if (d.shared) {
      if (seenDerivationIds.has(d.id)) {
        return seenDerivationIds.get(d.id)!;
      }
      const def = definitionsById.get(d.id);
      if (def && !expandingShared.has(d.id)) {
        expandingShared.add(d.id);
        const resolvedId = visit({ ...def, shared: false }, false);
        expandingShared.delete(d.id);
        return resolvedId;
      }
      const label = formatNodeFact(d, syntax, name, prefixes);
      const subjectIri = !d.relation && d.triple.s.type === 'uri' ? d.triple.s.value : undefined;
      const id = nextId('S');
      nodes.push({
        id,
        kind: 'shared',
        label,
        badge: 'shared ref (*)',
        title: `Shared premise (proved in an earlier derivation, #${d.id}): ${label}`,
        iri: subjectIri,
        dashed: true,
      });
      seenDerivationIds.set(d.id, id);
      return id;
    }

    const label = formatNodeFact(d, syntax, name, prefixes);
    const subjectIri = !d.relation && d.triple.s.type === 'uri' ? d.triple.s.value : undefined;

    if (d.kind === 'asserted' && d.missing) {
      const id = nextId('M');
      nodes.push({
        id,
        kind: 'missing',
        label,
        badge: `? ${missingLabel}`,
        title: `Missing fact: ${label}`,
        iri: subjectIri,
        dashed: true,
      });
      seenDerivationIds.set(d.id, id);
      return id;
    }

    if (d.kind === 'asserted') {
      const id = nextId('F');
      const badge = graphBadge(d.graph, prefixes);
      nodes.push({
        id,
        kind: 'asserted',
        label,
        badge,
        title: `${badge}: ${label}`,
        iri: subjectIri,
      });
      seenDerivationIds.set(d.id, id);
      return id;
    }

    if (d.kind === 'axiom') {
      const id = nextId('A');
      const rule = d.rule?.name ?? 'axiom';
      nodes.push({
        id,
        kind: 'axiom',
        label,
        badge: `axiom · ${rule}`,
        title: `Axiom (${rule}): ${label}`,
        iri: subjectIri,
      });
      seenDerivationIds.set(d.id, id);
      return id;
    }

    if (d.kind === 'ref' || d.kind === 'unexplained') {
      const id = nextId('U');
      const badge = d.kind === 'ref' ? 'derived deeper …' : 'search budget limit';
      nodes.push({
        id,
        kind: d.kind,
        label,
        badge,
        title: `${badge}: ${label}`,
        iri: subjectIri,
        dashed: true,
      });
      seenDerivationIds.set(d.id, id);
      return id;
    }

    const factId = nextId(isRoot ? 'C' : 'N');
    if (isRoot && isHypothetical) {
      nodes.push({
        id: factId,
        kind: 'hypothetical',
        label,
        badge: '? Hypothetical',
        title: `Hypothetical conclusion: ${label}`,
        iri: subjectIri,
        dashed: true,
      });
    } else {
      nodes.push({
        id: factId,
        kind: isRoot ? 'conclusion' : 'derived',
        label,
        badge: isRoot ? '✓ conclusion' : 'derived',
        title: `${isRoot ? 'Conclusion' : 'Derived fact'}: ${label}`,
        iri: subjectIri,
      });
    }
    seenDerivationIds.set(d.id, factId);

    const { label: rLabel, badge: rBadge } = ruleTitle(d.rule);
    const ruleId = nextId('R');
    nodes.push({
      id: ruleId,
      kind: 'rule',
      label: rLabel,
      badge: rBadge,
      title: `Rule ${d.rule?.name ?? 'rule'}${d.rule?.profile ? ` (${d.rule.profile})` : ''}`,
    });
    addEdge(ruleId, factId, isRoot && isHypothetical);

    for (const b of d.builtins ?? []) {
      const bid = nextId('B');
      nodes.push({
        id: bid,
        kind: 'builtin',
        label: b.call,
        badge: 'where ✓',
        title: `Condition: ${b.call}`,
        dashed: true,
      });
      addEdge(bid, ruleId, true);
    }

    for (const p of d.premises ?? []) {
      const pid = visit(p, false);
      const isMissing = p.kind === 'asserted' && !!p.missing;
      addEdge(pid, ruleId, isMissing);
    }

    return factId;
  }

  visit(tree, true);

  const rootLabel = formatNodeFact(tree, syntax, name, prefixes);
  const missingCount = nodes.filter((n) => n.kind === 'missing').length;
  const notices: FlowNotice[] = [...(opts.notices ?? [])];
  if (opts.inconsistent === true) {
    notices.push({
      level: 'error',
      text: 'Inconsistency warning: adding these facts introduces a new inconsistency',
    });
  } else if (opts.consistencyComplete === false || (isHypothetical && opts.inconsistent === null)) {
    notices.push({
      level: 'warning',
      text: 'Note: consistency check is incomplete',
    });
  }
  if (opts.incompleteSearch) {
    notices.push({
      level: 'warning',
      text: 'Search incomplete: other hypotheses may exist',
    });
  }
  if (opts.partial) {
    notices.push({
      level: 'warning',
      text: `Partial derivation: ${opts.partialReason || 'a limit was reached'}`,
    });
  } else if (opts.more) {
    notices.push({
      level: 'info',
      text: 'Additional derivations exist',
    });
  }
  if (opts.stale) {
    notices.push({
      level: 'warning',
      text: opts.staleMessage || 'Stale inferences: explains closure as previously computed',
    });
  }
  if (opts.readAtHead) {
    notices.push({
      level: 'warning',
      text: 'History fallback: explains current data at head',
    });
  }

  const subgraphTitle =
    opts.heading ??
    (isHypothetical
      ? missingCount > 0
        ? `Hypothesis: ${missingCount} missing fact${missingCount === 1 ? '' : 's'}`
        : 'Hypothesis'
      : undefined);

  const summary = isHypothetical
    ? `Hypothetical proof flow for ${rootLabel}: ${nodes.length} nodes, ${edges.length} edges, ${missingCount} missing fact${missingCount === 1 ? '' : 's'}.`
    : `Proof flow for ${rootLabel}: ${nodes.length} nodes, ${edges.length} edges.`;

  return {
    nodes,
    edges,
    summary,
    ...(subgraphTitle ? { subgraphTitle } : {}),
    ...(notices.length ? { notices } : {}),
  };
}

export type JustificationFlowInput = {
  facts: SupportFact[];
  targetLabel: string;
  targetBadge?: string;
  targetIri?: string;
  incomplete?: boolean;
  stale?: boolean | null;
  commitsSince?: number | null;
  heading?: string;
  notices?: FlowNotice[];
};

/** Build a directed flow graph for an EL/DL minimal justification (TBox + ABox → finding). */
export function buildJustificationFlow(
  input: JustificationFlowInput,
  syntax: ProofSyntax,
  prefixes: PrefixMap,
): FlowGraph {
  const triples: WhyTriple[] = input.facts.map(({ triple: [s, p, o] }) => ({ s, p, o }));
  const name = namer(triples, prefixes);
  const nodes: FlowNode[] = [];
  const edges: FlowEdge[] = [];

  const targetId = 'X1';
  const targetBadge = input.targetBadge ?? '⊥ finding';
  nodes.push({
    id: targetId,
    kind: 'finding',
    label: input.targetLabel,
    badge: targetBadge,
    title: `${targetBadge}: ${input.targetLabel}`,
    iri: input.targetIri,
  });

  if (input.facts.length === 0) {
    nodes.push({
      id: 'R1',
      kind: 'rule',
      label: 'Rule program',
      badge: 'no asserted facts',
      title: 'The rule program entails this without asserted facts.',
    });
    edges.push({ id: 'e1', from: 'R1', to: targetId });
  } else {
    const schemaFacts = input.facts.filter((f) => f.role === 'schema');
    const dataFacts = input.facts.filter((f) => f.role !== 'schema');
    let seq = 0;

    const pushFact = (fact: SupportFact, isSchema: boolean) => {
      const triple: WhyTriple = { s: fact.triple[0], p: fact.triple[1], o: fact.triple[2] };
      const label = formatFactText(triple, syntax, name, prefixes);
      const graphText =
        fact.graph === 'default'
          ? 'default'
          : fact.graph.type === 'uri'
            ? displayIri(fact.graph.value, prefixes)
            : toSparql(fact.graph);
      const id = `${isSchema ? 'T' : 'A'}${++seq}`;
      const badge = `${isSchema ? 'TBox' : 'ABox'} · ${graphText}`;
      nodes.push({
        id,
        kind: isSchema ? 'tbox' : 'abox',
        label,
        badge,
        title: `${isSchema ? 'TBox axiom' : 'ABox assertion'} (${graphText}): ${label}`,
        iri: triple.s.type === 'uri' ? triple.s.value : undefined,
      });
      edges.push({ id: `e${edges.length + 1}`, from: id, to: targetId });
    };

    for (const f of schemaFacts) pushFact(f, true);
    for (const f of dataFacts) pushFact(f, false);
  }

  const notices: FlowNotice[] = [...(input.notices ?? [])];
  if (input.incomplete) {
    notices.push({
      level: 'warning',
      text: 'Support search incomplete: other justifications may exist',
    });
  }
  if (input.stale === true) {
    const behind =
      typeof input.commitsSince === 'number' && input.commitsSince > 0
        ? ` (${input.commitsSince} ${input.commitsSince === 1 ? 'commit' : 'commits'} behind)`
        : '';
    notices.push({
      level: 'warning',
      text: `Stale inferences${behind}: findings using inferences may be outdated`,
    });
  } else if (input.stale === null) {
    notices.push({
      level: 'warning',
      text: 'Stale inferences (freshness unknown): findings using inferences may be outdated',
    });
  }

  const summary = `Justification flow for ${input.targetLabel}: ${input.facts.length} support fact${input.facts.length === 1 ? '' : 's'}.`;
  return {
    nodes,
    edges,
    summary,
    ...(input.heading ? { subgraphTitle: input.heading } : {}),
    ...(notices.length ? { notices } : {}),
  };
}

/** Truncate single-line text to at most `maxChars` characters with an ellipsis. */
export function truncateText(text: string, maxChars: number): string {
  const clean = text.replace(/\s+/g, ' ').trim();
  if (maxChars <= 0) return '';
  if (clean.length <= maxChars) return clean;
  if (maxChars === 1) return '…';
  return clean.slice(0, maxChars - 1) + '…';
}

/** Wrap text into at most `maxLines` lines, each strictly bounded to `maxChars` characters. */
export function wrapLabel(
  text: string,
  maxChars: number,
  maxLines: number,
  breakWords = false,
): string[] {
  const clean = text.replace(/\s+/g, ' ').trim();
  if (maxChars <= 0 || maxLines <= 0) return [''];
  if (clean.length <= maxChars) return [clean];
  const words = clean
    .split(' ')
    .flatMap((w) =>
      breakWords && w.length > maxChars
        ? (w.match(new RegExp(`.{1,${maxChars}}`, 'gu')) ?? [w])
        : [w],
    );
  const lines: string[] = [];
  let cur = '';
  let overflowed = false;

  for (let i = 0; i < words.length; i++) {
    const word = words[i];
    const candidate = cur ? `${cur} ${word}` : word;
    if (candidate.length <= maxChars) {
      cur = candidate;
      continue;
    }
    if (cur) {
      lines.push(cur);
      cur = '';
      if (lines.length === maxLines) {
        overflowed = true;
        break;
      }
    }
    if (word.length <= maxChars) {
      cur = word;
    } else {
      lines.push(truncateText(word, maxChars));
      if (lines.length === maxLines) {
        if (i + 1 < words.length) overflowed = true;
        break;
      }
    }
  }

  if (cur && lines.length < maxLines) {
    lines.push(truncateText(cur, maxChars));
  } else if (cur) {
    overflowed = true;
  }

  if (overflowed && lines.length === maxLines) {
    const last = lines[maxLines - 1];
    if (!last.endsWith('…')) {
      lines[maxLines - 1] =
        last.length >= maxChars
          ? maxChars === 1
            ? '…'
            : `${last.slice(0, maxChars - 1).trimEnd()}…`
          : `${last}…`;
    }
  }

  return lines.length ? lines : [''];
}

/**
 * The sizes of a diagram. A narrow one, such as Explore's side panel holds, puts the same
 * labels on more and shorter lines, so that two premises side by side need no scaling.
 */
const FLOW_SIZES = {
  wide: {
    minTotal: 320,
    padX: 24,
    gapX: 20,
    rule: { chars: 28, badge: 28, lines: 2, min: 144, max: 240 },
    fact: { chars: 34, badge: 34, lines: 3, min: 176, max: 280 },
  },
  narrow: {
    minTotal: 240,
    padX: 8,
    gapX: 12,
    rule: { chars: 20, badge: 20, lines: 3, min: 104, max: 160 },
    fact: { chars: 20, badge: 24, lines: 5, min: 104, max: 160 },
  },
};

/** The layout of `graph` for a box `available` px wide: the wide one unless only the narrow fits. */
export function fitFlowGraph(graph: FlowGraph, available: number): FlowLayout {
  const wide = layoutFlowGraph(graph);
  if (available <= 0 || wide.width <= available) return wide;
  return layoutFlowGraph(graph, 'narrow');
}

/** Deterministic layered DAG layout flowing top-to-bottom from premises to conclusion. */
export function layoutFlowGraph(
  graph: FlowGraph,
  size: keyof typeof FLOW_SIZES = 'wide',
): FlowLayout {
  const sizes = FLOW_SIZES[size];
  if (graph.nodes.length === 0) {
    return { width: sizes.minTotal, height: 120, nodes: [], edges: [] };
  }

  const byId = new Map(graph.nodes.map((n) => [n.id, n]));
  const incoming = new Map<string, string[]>();
  const outgoing = new Map<string, string[]>();
  for (const n of graph.nodes) {
    incoming.set(n.id, []);
    outgoing.set(n.id, []);
  }
  for (const e of graph.edges) {
    if (byId.has(e.from) && byId.has(e.to)) {
      outgoing.get(e.from)!.push(e.to);
      incoming.get(e.to)!.push(e.from);
    }
  }

  // Kahn's topological sort + longest-path layer assignment from leaves.
  const inDegree = new Map<string, number>();
  for (const n of graph.nodes) inDegree.set(n.id, incoming.get(n.id)!.length);
  const queue: string[] = [];
  for (const n of graph.nodes) {
    if (inDegree.get(n.id) === 0) queue.push(n.id);
  }
  const layer = new Map<string, number>();
  for (const n of graph.nodes) layer.set(n.id, 0);

  const visited = new Set<string>();
  while (queue.length > 0) {
    const id = queue.shift()!;
    visited.add(id);
    const l = layer.get(id) ?? 0;
    for (const next of outgoing.get(id) ?? []) {
      layer.set(next, Math.max(layer.get(next) ?? 0, l + 1));
      const rem = (inDegree.get(next) ?? 1) - 1;
      inDegree.set(next, rem);
      if (rem === 0) queue.push(next);
    }
  }
  // Guard against any unexpected cycle by assigning remaining nodes to layer 0.
  for (const n of graph.nodes) {
    if (!visited.has(n.id)) layer.set(n.id, 0);
  }

  // A narrow diagram draws each given fact just above the step that uses it, so that a chain
  // of steps is as wide as one step. The wide one keeps all the given facts in one row.
  if (size === 'narrow') {
    for (const n of graph.nodes) {
      const next = outgoing.get(n.id)!;
      if (visited.has(n.id) && !incoming.get(n.id)!.length && next.length)
        layer.set(n.id, Math.max(0, Math.min(...next.map((id) => layer.get(id) ?? 0)) - 1));
    }
  }

  const maxLayer = Math.max(0, ...layer.values());
  const layers: FlowNode[][] = Array.from({ length: maxLayer + 1 }, () => []);
  for (const n of graph.nodes) {
    layers[layer.get(n.id) ?? 0].push(n);
  }

  // Order nodes within each layer using predecessor barycenter to minimize crossings.
  const orderIndex = new Map<string, number>();
  layers[0].forEach((n, i) => orderIndex.set(n.id, i));
  for (let l = 1; l <= maxLayer; l++) {
    const row = layers[l];
    row.sort((a, b) => {
      const avg = (id: string) => {
        const preds = incoming.get(id) ?? [];
        if (!preds.length) return Number.MAX_SAFE_INTEGER;
        return preds.reduce((s, p) => s + (orderIndex.get(p) ?? 0), 0) / preds.length;
      };
      return avg(a.id) - avg(b.id);
    });
    row.forEach((n, i) => orderIndex.set(n.id, i));
  }

  const PAD_X = sizes.padX;
  const PAD_Y = 20;
  const GAP_X = sizes.gapX;
  const GAP_Y = 38;
  const LINE_H = 15;

  const sized = new Map<
    string,
    { width: number; height: number; badgeText: string; lines: string[]; pill: boolean }
  >();
  for (const n of graph.nodes) {
    const pill = n.kind === 'rule' || n.kind === 'builtin';
    const box = pill ? sizes.rule : sizes.fact;
    const badgeText = truncateText(n.badge, box.badge);
    const lines = wrapLabel(n.label, box.chars, box.lines, size === 'narrow');
    const longest = Math.max(badgeText.length, ...lines.map((l) => l.length));
    const inset = size === 'narrow' ? 16 : 28;
    const width = Math.max(box.min, Math.min(box.max, longest * (pill ? 7 : 6.8) + inset));
    const height = (pill ? 28 : 32) + lines.length * LINE_H;
    sized.set(n.id, { width, height, badgeText, lines, pill });
  }

  const rowWidths = layers.map((row) =>
    row.length === 0
      ? 0
      : row.reduce((sum, n) => sum + sized.get(n.id)!.width, 0) + (row.length - 1) * GAP_X,
  );
  const totalWidth = Math.max(sizes.minTotal, Math.max(...rowWidths) + PAD_X * 2);

  const positioned: PositionedNode[] = [];
  const posById = new Map<string, PositionedNode>();
  let curY = PAD_Y;
  for (let l = 0; l <= maxLayer; l++) {
    const row = layers[l];
    const rowH = row.reduce((m, n) => Math.max(m, sized.get(n.id)!.height), 0);
    let curX = (totalWidth - rowWidths[l]) / 2;
    for (const n of row) {
      const s = sized.get(n.id)!;
      const node: PositionedNode = {
        ...n,
        layer: l,
        x: Math.round(curX),
        y: Math.round(curY + (rowH - s.height) / 2),
        width: Math.round(s.width),
        height: Math.round(s.height),
        badgeText: s.badgeText,
        lines: s.lines,
        pill: s.pill,
      };
      positioned.push(node);
      posById.set(n.id, node);
      curX += s.width + GAP_X;
    }
    curY += rowH + GAP_Y;
  }

  const totalHeight = Math.max(120, Math.round(curY - GAP_Y + PAD_Y));
  const positionedEdges: PositionedEdge[] = [];
  for (const e of graph.edges) {
    const from = posById.get(e.from);
    const to = posById.get(e.to);
    if (!from || !to) continue;
    const x1 = Math.round(from.x + from.width / 2);
    const y1 = Math.round(from.y + from.height);
    const x2 = Math.round(to.x + to.width / 2);
    const y2 = Math.round(to.y);
    const midY = Math.round((y1 + y2) / 2);
    positionedEdges.push({
      ...e,
      path: `M ${x1} ${y1} C ${x1} ${midY}, ${x2} ${midY}, ${x2} ${y2}`,
    });
  }

  return {
    width: Math.round(totalWidth),
    height: totalHeight,
    nodes: positioned,
    edges: positionedEdges,
  };
}

/**
 * Compute all ancestor and descendant nodes and connecting edges along every directed
 * path passing through `activeNodeId`.
 */
export function computeActivePath(
  graph: FlowGraph,
  activeNodeId: string | null,
): { nodes: Set<string>; edges: Set<string> } {
  const activeNodes = new Set<string>();
  const activeEdges = new Set<string>();
  if (!activeNodeId) return { nodes: activeNodes, edges: activeEdges };

  const incoming = new Map<string, FlowEdge[]>();
  const outgoing = new Map<string, FlowEdge[]>();
  for (const n of graph.nodes) {
    incoming.set(n.id, []);
    outgoing.set(n.id, []);
  }
  for (const e of graph.edges) {
    incoming.get(e.to)?.push(e);
    outgoing.get(e.from)?.push(e);
  }
  if (!incoming.has(activeNodeId)) return { nodes: activeNodes, edges: activeEdges };

  activeNodes.add(activeNodeId);

  // Upstream (ancestors)
  const upQueue = [activeNodeId];
  const upSeen = new Set<string>([activeNodeId]);
  while (upQueue.length > 0) {
    const cur = upQueue.shift()!;
    for (const e of incoming.get(cur) ?? []) {
      activeEdges.add(e.id);
      if (!upSeen.has(e.from)) {
        upSeen.add(e.from);
        activeNodes.add(e.from);
        upQueue.push(e.from);
      }
    }
  }

  // Downstream (descendants)
  const downQueue = [activeNodeId];
  const downSeen = new Set<string>([activeNodeId]);
  while (downQueue.length > 0) {
    const cur = downQueue.shift()!;
    for (const e of outgoing.get(cur) ?? []) {
      activeEdges.add(e.id);
      if (!downSeen.has(e.to)) {
        downSeen.add(e.to);
        activeNodes.add(e.to);
        downQueue.push(e.to);
      }
    }
  }

  return { nodes: activeNodes, edges: activeEdges };
}

function escapeMermaidLabel(text: string): string {
  let out = '';
  for (const ch of text) {
    const cp = ch.codePointAt(0) ?? 0;
    if (
      cp < 0x20 ||
      cp === 0x7f ||
      (cp >= 0x80 && cp <= 0x9f) ||
      cp === 0x200e ||
      cp === 0x200f ||
      cp === 0x2028 ||
      cp === 0x2029 ||
      (cp >= 0x202a && cp <= 0x202e) ||
      (cp >= 0x2066 && cp <= 0x2069)
    ) {
      out += `\\u${cp.toString(16).toUpperCase().padStart(4, '0')}`;
      continue;
    }
    switch (ch) {
      case '&':
        out += '&amp;';
        break;
      case '"':
        out += '&quot;';
        break;
      case '<':
        out += '&lt;';
        break;
      case '>':
        out += '&gt;';
        break;
      case '#':
        out += '#35;';
        break;
      case ';':
        out += '#59;';
        break;
      case '[':
        out += '#91;';
        break;
      case ']':
        out += '#93;';
        break;
      case '(':
        out += '#40;';
        break;
      case ')':
        out += '#41;';
        break;
      case '{':
        out += '#123;';
        break;
      case '}':
        out += '#125;';
        break;
      case '`':
        out += '#96;';
        break;
      case '|':
        out += '#124;';
        break;
      case '\\':
        out += '#92;';
        break;
      default:
        out += ch;
    }
  }
  return out;
}

/** Export any FlowGraph as a valid, properly escaped Mermaid `flowchart TD` diagram. */
export function flowToMermaid(graph: FlowGraph): string {
  const lines: string[] = ['flowchart TD'];
  const classes = new Set<FlowNodeKind>();
  const hasSubgraph = !!graph.subgraphTitle;
  const pad = hasSubgraph ? '    ' : '  ';

  if (graph.subgraphTitle) {
    lines.push(`  subgraph H1["${escapeMermaidLabel(graph.subgraphTitle)}"]`);
  }

  for (const n of graph.nodes) {
    classes.add(n.kind);
    const full = n.badge ? `${n.badge}: ${n.label}` : n.label;
    const escaped = escapeMermaidLabel(full);
    if (n.kind === 'rule' || n.kind === 'builtin') {
      lines.push(`${pad}${n.id}(["${escaped}"]):::${n.kind}`);
    } else {
      lines.push(`${pad}${n.id}["${escaped}"]:::${n.kind}`);
    }
  }
  for (const e of graph.edges) {
    lines.push(`${pad}${e.from} ${e.dashed ? '-.->' : '-->'} ${e.to}`);
  }

  if (hasSubgraph) {
    lines.push('  end');
  }

  for (const [idx, notice] of (graph.notices ?? []).entries()) {
    const cls: FlowNodeKind = notice.level === 'error' ? 'finding' : 'warning';
    classes.add(cls);
    const prefix = notice.level === 'info' ? 'Note' : '⚠';
    const label =
      notice.text.startsWith('⚠') || notice.text.startsWith('Note:')
        ? notice.text
        : `${prefix} ${notice.text}`;
    lines.push(`  W${idx + 1}["${escapeMermaidLabel(label)}"]:::${cls}`);
  }

  const classDefs: Record<FlowNodeKind, string> = {
    asserted: 'classDef asserted fill:#ecfdf5,stroke:#059669,color:#065f46',
    missing: 'classDef missing fill:#fffbeb,stroke:#d97706,stroke-dasharray:5 5,color:#92400e',
    axiom: 'classDef axiom fill:#eff6ff,stroke:#2563eb,color:#1e40af',
    rule: 'classDef rule fill:#fdf4ff,stroke:#9333ea,color:#6b21a8',
    builtin: 'classDef builtin fill:#fefce8,stroke:#ca8a04,color:#854d0e',
    derived: 'classDef derived fill:#f8fafc,stroke:#475569,color:#0f172a',
    conclusion: 'classDef conclusion fill:#ecfdf5,stroke:#059669,stroke-width:2px,color:#064e3b',
    hypothetical:
      'classDef hypothetical fill:#fffbeb,stroke:#d97706,stroke-width:2px,stroke-dasharray:5 5,color:#92400e',
    ref: 'classDef ref fill:#f1f5f9,stroke:#64748b,stroke-dasharray:3 3,color:#334155',
    shared: 'classDef shared fill:#f1f5f9,stroke:#64748b,stroke-dasharray:3 3,color:#334155',
    unexplained:
      'classDef unexplained fill:#f1f5f9,stroke:#64748b,stroke-dasharray:3 3,color:#334155',
    tbox: 'classDef tbox fill:#fdf4ff,stroke:#9333ea,color:#6b21a8',
    abox: 'classDef abox fill:#ecfeff,stroke:#0891b2,color:#155e75',
    finding: 'classDef finding fill:#fef2f2,stroke:#dc2626,stroke-width:2px,color:#991b1b',
    warning:
      'classDef warning fill:#fffbeb,stroke:#d97706,stroke-width:1.5px,stroke-dasharray:4 4,color:#92400e',
  };

  for (const kind of classes) {
    lines.push(`  ${classDefs[kind]}`);
  }
  return `${lines.join('\n')}\n`;
}

export function termShort(term: Term, prefixes: PrefixMap): string {
  if (term.type === 'uri') return displayIri(term.value, prefixes);
  if (term.type === 'bnode') return `_:${term.value}`;
  return toSparql(term);
}
