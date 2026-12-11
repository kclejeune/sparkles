import { describe, expect, it } from 'vitest';
import {
  buildClassificationTelemetry,
  classificationCompleteness,
  clusterUnsatisfiableClasses,
  compareReasoningRuns,
  diffNodeBadge,
  edgeKey,
  extractQlRewriteInfo,
  isSameAsPredicate,
  materializationCompleteness,
  mergeHierarchyDiff,
  OWL_SAME_AS,
  parentsFromChildrenMap,
  processSameAsGraph,
} from './reasoning-ux';
import { OWL_NOTHING, OWL_THING, type Classification } from './ontology';
import type { GEdge, GNode } from './components/GraphView.svelte';

const EX = 'http://example.org/';

describe('clusterUnsatisfiableClasses', () => {
  it('separates root unsatisfiable classes from propagated downstream subclasses', () => {
    const unsat = [
      `${EX}RootA`,
      `${EX}MidA`,
      `${EX}LeafA1`,
      `${EX}LeafA2`,
      `${EX}RootB`,
      OWL_NOTHING,
    ];
    const parents = new Map<string, string[]>([
      [`${EX}RootA`, [`${EX}GoodParent`]],
      [`${EX}MidA`, [`${EX}RootA`]],
      [`${EX}LeafA1`, [`${EX}MidA`]],
      [`${EX}LeafA2`, [`${EX}MidA`]],
      [`${EX}RootB`, [`${EX}GoodParent`]],
    ]);

    const report = clusterUnsatisfiableClasses(unsat, parents);

    expect(report.total).toBe(5);
    expect(report.roots.map((r) => r.iri)).toEqual([`${EX}RootA`, `${EX}RootB`]);
    expect(report.roots[0].downstreamCount).toBe(3);
    expect(report.roots[0].downstream).toEqual([`${EX}LeafA1`, `${EX}LeafA2`, `${EX}MidA`]);
    expect(report.roots[1].downstreamCount).toBe(0);

    expect(report.roleOf.get(`${EX}RootA`)).toBe('root');
    expect(report.roleOf.get(`${EX}LeafA1`)).toBe('downstream');
    const leaf = report.downstream.find((d) => d.iri === `${EX}LeafA1`);
    expect(leaf?.causedBy).toEqual([`${EX}RootA`]);
    expect(leaf?.chain).toEqual([`${EX}LeafA1`, `${EX}MidA`, `${EX}RootA`]);
  });

  it('groups mutually cyclic root unsatisfiable classes into one root SCC', () => {
    const unsat = [`${EX}Cycle1`, `${EX}Cycle2`, `${EX}Child`];
    const parents = new Map<string, string[]>([
      [`${EX}Cycle1`, [`${EX}Cycle2`]],
      [`${EX}Cycle2`, [`${EX}Cycle1`]],
      [`${EX}Child`, [`${EX}Cycle2`]],
    ]);

    const report = clusterUnsatisfiableClasses(unsat, parents);

    expect(report.roots).toHaveLength(1);
    expect(report.roots[0].members).toEqual([`${EX}Cycle1`, `${EX}Cycle2`]);
    expect(report.roots[0].downstreamCount).toBe(1);
    expect(report.downstream).toHaveLength(1);
    expect(report.downstream[0].iri).toBe(`${EX}Child`);
    expect(report.downstream[0].causedBy).toEqual([`${EX}Cycle1`]);
  });

  it('handles diamond propagation from multiple roots cleanly', () => {
    const unsat = [`${EX}R1`, `${EX}R2`, `${EX}Join`];
    const parents = new Map<string, string[]>([[`${EX}Join`, [`${EX}R1`, `${EX}R2`]]]);

    const report = clusterUnsatisfiableClasses(unsat, parents);
    expect(report.roots).toHaveLength(2);
    expect(report.downstream).toHaveLength(1);
    expect(report.downstream[0].causedBy).toEqual([`${EX}R1`, `${EX}R2`]);
  });

  it('returns empty report when no classes are unsatisfiable', () => {
    const report = clusterUnsatisfiableClasses([OWL_NOTHING], new Map());
    expect(report.total).toBe(0);
    expect(report.roots).toEqual([]);
    expect(report.downstream).toEqual([]);
  });
});

describe('mergeHierarchyDiff', () => {
  const assertedParents = parentsFromChildrenMap(
    [`${EX}Animal`],
    new Map([
      [`${EX}Animal`, [`${EX}Mammal`, `${EX}BadRoot`]],
      [`${EX}BadRoot`, [`${EX}BadChild`]],
    ]),
  );

  const classification: Pick<Classification, 'nodes' | 'unsatisfiable' | 'incomplete'> = {
    nodes: [
      {
        node: 0,
        classes: [OWL_THING],
        parents: [],
        parentClasses: [],
        children: 1,
      },
      {
        node: 1,
        classes: [`${EX}Animal`],
        parents: [0],
        parentClasses: [OWL_THING],
        children: 2,
      },
      {
        node: 2,
        classes: [`${EX}Mammal`, `${EX}WarmBlooded`],
        parents: [1],
        parentClasses: [`${EX}Animal`],
        children: 1,
      },
      {
        node: 3,
        classes: [`${EX}Whale`],
        parents: [2],
        parentClasses: [`${EX}Mammal`],
        children: 0,
      },
    ],
    unsatisfiable: [`${EX}BadRoot`, `${EX}BadChild`],
    incomplete: [`${EX}Whale`],
  };

  it('overlays newly inferred superclasses, equivalences, disjoints, and unsat roles in diff mode', () => {
    const disjoints = new Map([[`${EX}Mammal`, [`${EX}Reptile`]]]);
    const merged = mergeHierarchyDiff({
      mode: 'diff',
      assertedParents,
      classification,
      disjoints,
    });

    expect(merged.edgeOrigin.get(edgeKey(`${EX}Mammal`, `${EX}Whale`))).toBe('inferred');
    expect(merged.edgeOrigin.get(edgeKey(`${EX}Animal`, `${EX}Mammal`))).toBe('asserted');
    expect(merged.stats.newInferredEdges).toBeGreaterThanOrEqual(2);
    expect(merged.stats.equivalentGroups).toBe(1);
    expect(merged.stats.unsatisfiableTotal).toBe(2);
    expect(merged.stats.rootUnsatisfiable).toBe(1);
    expect(merged.stats.downstreamUnsatisfiable).toBe(1);

    const whaleBadge = diffNodeBadge(merged.meta.get(`${EX}Whale`), 'diff');
    expect(whaleBadge.text).toContain('+1 inferred');
    expect(whaleBadge.text).toContain('open');
    expect(whaleBadge.tone).toBe('warn');

    const mammalBadge = diffNodeBadge(merged.meta.get(`${EX}Mammal`), 'diff');
    expect(mammalBadge.text).toContain('≡ 2');
    expect(mammalBadge.text).toContain('⊥ 1');

    const rootUnsatBadge = diffNodeBadge(merged.meta.get(`${EX}BadRoot`), 'diff');
    expect(rootUnsatBadge.text).toContain('Unsat root');
    expect(rootUnsatBadge.tone).toBe('danger');
  });

  it('keeps only asserted edges in asserted mode', () => {
    const merged = mergeHierarchyDiff({
      mode: 'asserted',
      assertedParents,
      classification,
    });
    expect(merged.edgeOrigin.get(edgeKey(`${EX}Mammal`, `${EX}Whale`))).toBeUndefined();
    expect(merged.edgeOrigin.get(edgeKey(`${EX}Animal`, `${EX}Mammal`))).toBe('asserted');
  });
});

describe('extractQlRewriteInfo', () => {
  it('extracts Rewrite and Reason operators, union counts, and owlQl profile status', () => {
    const info = extractQlRewriteInfo({
      explain: {
        algebra: '(union (bgp (?s a ex:Professor)) (bgp (?s ex:teaches ?o)))',
        plan: {
          operator: 'Reason',
          description: 'query-time reasoning: owl-ql',
          columns: ['s', 'o'],
          sortedOn: [],
          estimatedRows: 10,
          estimatedCost: 1,
          actualRows: 10,
          timeMs: 2.0,
          cached: false,
          counters: { derived: 0, tables: 0, cached: 0 },
          children: [
            {
              operator: 'Rewrite',
              description: 'OWL 2 QL UCQ rewriting',
              columns: ['s', 'o'],
              sortedOn: [],
              estimatedRows: 10,
              estimatedCost: 1,
              actualRows: 10,
              cached: false,
              counters: { branches: 4 },
              timeMs: 1.8,
              children: [],
            },
          ],
        },
      },
      derivation: { mode: 'demand', derived: 0, tables: 0, cached: 0 },
      owlQl: { axioms: 24, outsideCount: 2, checkedAt: 5 },
      profile: 'owl-ql',
    });

    expect(info.hasReasoningOps).toBe(true);
    expect(info.isQlRewrite).toBe(true);
    expect(info.operators).toHaveLength(2);
    expect(info.totalBranches).toBe(4);
    expect(info.unionCount).toBe(1);
    expect(info.owlQl?.outsideCount).toBe(2);
  });
});

describe('compareReasoningRuns', () => {
  it('computes row-count and latency deltas against the Off baseline', () => {
    const cmp = compareReasoningRuns(
      { mode: 'false', profile: '', label: 'Off', rows: 10, elapsedMs: 2.5 },
      { mode: 'demand', profile: 'owl-ql', label: 'demand (owl-ql)', rows: 25, elapsedMs: 5.0 },
    );
    expect(cmp.rowDelta).toBe(15);
    expect(cmp.rowDeltaPct).toBe(150);
    expect(cmp.latencyDeltaMs).toBe(2.5);
    expect(cmp.latencyRatio).toBe(2);
  });
});

describe('processSameAsGraph', () => {
  const nodes: GNode[] = [
    { id: '<urn:a>', label: 'Alice', kind: 'iri', focus: true },
    { id: '<urn:a2>', label: 'Alice (alias)', kind: 'iri' },
    { id: '<urn:a3>', label: 'Alice (dup)', kind: 'iri' },
    { id: '<urn:b>', label: 'Bob', kind: 'iri' },
  ];
  const edges: GEdge[] = [
    {
      id: 'e1',
      source: '<urn:a>',
      target: '<urn:a2>',
      label: 'owl:sameAs',
      triple: [
        { type: 'uri', value: 'urn:a' },
        { type: 'uri', value: OWL_SAME_AS },
        { type: 'uri', value: 'urn:a2' },
      ],
    },
    {
      id: 'e2',
      source: '<urn:a2>',
      target: '<urn:a3>',
      label: 'owl:sameAs',
      triple: [
        { type: 'uri', value: 'urn:a2' },
        { type: 'uri', value: OWL_SAME_AS },
        { type: 'uri', value: 'urn:a3' },
      ],
    },
    {
      id: 'e3',
      source: '<urn:a2>',
      target: '<urn:b>',
      label: 'foaf:knows',
    },
    {
      id: 'e4',
      source: '<urn:a>',
      target: '<urn:b>',
      label: 'foaf:knows',
    },
  ];

  it('detects owl:sameAs predicates and tags edges when expanded', () => {
    expect(isSameAsPredicate(edges[0])).toBe(true);
    expect(isSameAsPredicate(edges[2])).toBe(false);

    const expanded = processSameAsGraph(nodes, edges, false);
    expect(expanded.sameAsEdgeCount).toBe(2);
    expect(expanded.clusters).toHaveLength(1);
    expect(new Set(expanded.clusters[0].members)).toEqual(
      new Set(['<urn:a>', '<urn:a2>', '<urn:a3>']),
    );
    expect(expanded.nodes).toHaveLength(4);
    expect(expanded.edges.filter((e) => e.isSameAs)).toHaveLength(2);
  });

  it('folds connected owl:sameAs clusters into representative nodes and deduplicates incident edges', () => {
    const collapsed = processSameAsGraph(nodes, edges, true);
    expect(collapsed.nodes).toHaveLength(2);
    const rep = collapsed.nodes.find((n) => n.id === '<urn:a>');
    expect(rep?.sameAsCount).toBe(3);
    expect(rep?.label).toBe('Alice (≡ 3)');
    expect(collapsed.edges).toHaveLength(1);
    expect(collapsed.edges[0].source).toBe('<urn:a>');
    expect(collapsed.edges[0].target).toBe('<urn:b>');
  });
});

describe('completeness and telemetry helpers', () => {
  it('classifies completeness states and builds proportional stage timings', () => {
    const sound: Classification = {
      commit: 10,
      tier: 'el',
      consistent: true,
      consistency: 'consistent',
      complete: true,
      completeForTaken: true,
      partial: false,
      classes: 100,
      nodeCount: 95,
      unsatisfiableCount: 0,
      unsatisfiable: [],
      excludedCount: 0,
      excluded: [],
      nodes: [],
      stats: {
        incremental: true,
        indexMs: 4,
        saturationMs: 10,
        taxonomyMs: 4,
        coverageMs: 2,
        contexts: 100,
        conclusions: 420,
        threads: 4,
        estimatedBytes: 1024 * 64,
      },
    };
    const tel = buildClassificationTelemetry(sound);
    expect(tel.completeness.label).toBe('Sound & Complete');
    expect(tel.completeness.tone).toBe('ok');
    expect(tel.totalMs).toBe(20);
    expect(tel.stages.map((s) => s.key)).toEqual(['index', 'saturation', 'taxonomy', 'coverage']);
    expect(tel.stages[1].pct).toBeCloseTo(50);

    const partialBadge = classificationCompleteness({
      ...sound,
      complete: false,
      completeForTaken: false,
      partial: true,
      incompleteCount: 7,
    });
    expect(partialBadge.label).toBe('Partial / Budget Cap');
    expect(partialBadge.tone).toBe('warn');

    const matCap = materializationCompleteness({
      profile: 'owl-rl',
      stale: false,
      warnings: ['maxInferred budget limit reached'],
    });
    expect(matCap.label).toBe('Partial / Budget Cap');
    expect(matCap.tone).toBe('warn');
  });
});
