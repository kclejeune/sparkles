import { describe, expect, it } from 'vitest';
import {
  buildClassJustificationInputs,
  buildClassificationTelemetry,
  classJustificationScopeNotice,
  classificationCompleteness,
  clusterDiagnosticUnsatFindings,
  clusterUnsatisfiableClasses,
  collectAssertedLevelCoverage,
  compareReasoningRuns,
  countUnionsInAlgebra,
  diffNodeBadge,
  edgeKey,
  editableReasonInputs,
  validImportLimit,
  extractQlRewriteInfo,
  formatJustificationError,
  isSameAsPredicate,
  lookupReasoningComparison,
  materializationCompleteness,
  mergeHierarchyDiff,
  OWL_SAME_AS,
  parentsFromChildrenMap,
  processSameAsGraph,
  reasoningSnapshotKey,
  snapshotRevisionOf,
  upsertReasoningSnapshot,
  type ReasoningSnapshotEntry,
} from './reasoning-ux';
import { ApiError } from './api';
import { OWL_NOTHING, OWL_THING, type Classification } from './ontology';
import type { GEdge, GNode } from './components/GraphView.svelte';

const EX = 'http://example.org/';

describe('editable reasoning inputs', () => {
  it('retains exclusions and a zero limit without editing the recorded settings', () => {
    const recorded = {
      dataGraphs: ['default'],
      ontologyGraphs: ['urn:ontology'],
      imports: 'fetch' as const,
      skipImports: ['urn:private'],
      maxImports: 0,
      locationMapping: [{ name: 'urn:public', altName: 'urn:local' }],
    };
    const draft = editableReasonInputs(recorded);
    expect(draft).toEqual(recorded);
    draft.skipImports?.push('urn:other');
    expect(recorded.skipImports).toEqual(['urn:private']);
  });

  it('uses the server default for older records and validates the inclusive bounds', () => {
    expect(
      editableReasonInputs({ dataGraphs: ['default'], ontologyGraphs: [], imports: 'none' }),
    ).toMatchObject({ maxImports: 100, skipImports: [] });
    for (const v of [0, 100, 1000]) expect(validImportLimit(v)).toBe(true);
    for (const v of [undefined, NaN, -1, 1.5, 1001]) expect(validImportLimit(v)).toBe(false);
  });
});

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

  it('handles a 10,000-node unsatisfiable chain iteratively without stack overflow (P1-4)', () => {
    const N = 10_000;
    const unsat: string[] = [];
    const parents = new Map<string, string[]>();
    for (let i = 0; i < N; i++) {
      const iri = `${EX}C${String(i).padStart(5, '0')}`;
      unsat.push(iri);
      if (i > 0) {
        parents.set(iri, [`${EX}C${String(i - 1).padStart(5, '0')}`]);
      }
    }

    const report = clusterUnsatisfiableClasses(unsat, parents);

    expect(report.total).toBe(N);
    expect(report.roots).toHaveLength(1);
    expect(report.roots[0].iri).toBe(`${EX}C00000`);
    expect(report.roots[0].downstreamCount).toBe(N - 1);
    expect(report.downstream).toHaveLength(N - 1);
    const deepest = report.downstream[report.downstream.length - 1];
    expect(deepest.iri).toBe(`${EX}C09999`);
    expect(deepest.causedBy).toEqual([`${EX}C00000`]);
    expect(deepest.chain[0]).toBe(`${EX}C09999`);
    expect(deepest.chain[deepest.chain.length - 1]).toBe(`${EX}C00000`);
  });
});

describe('clusterDiagnosticUnsatFindings (P1-3 path evidence)', () => {
  it('groups propagated unsatisfiable findings under their root using server path evidence', () => {
    const report = clusterDiagnosticUnsatFindings([
      {
        check: 'unsatisfiable-class',
        focus: { type: 'uri', value: `${EX}RootBad` },
        evidence: {
          path: [
            { type: 'uri', value: `${EX}RootBad` },
            { type: 'uri', value: OWL_NOTHING },
          ],
        },
      },
      {
        check: 'unsatisfiable-class',
        focus: { type: 'uri', value: `${EX}MidBad` },
        evidence: {
          path: [
            { type: 'uri', value: `${EX}MidBad` },
            { type: 'uri', value: `${EX}RootBad` },
            { type: 'uri', value: OWL_NOTHING },
          ],
        },
      },
      {
        check: 'unsatisfiable-class',
        focus: { type: 'uri', value: `${EX}LeafBad` },
        evidence: {
          path: [
            { type: 'uri', value: `${EX}LeafBad` },
            { type: 'uri', value: `${EX}MidBad` },
            { type: 'uri', value: `${EX}RootBad` },
            { type: 'uri', value: OWL_NOTHING },
          ],
        },
      },
    ]);

    expect(report.total).toBe(3);
    expect(report.roots.map((r) => r.iri)).toEqual([`${EX}RootBad`]);
    expect(report.roots[0].downstreamCount).toBe(2);
    expect(report.downstream.map((d) => d.iri)).toEqual([`${EX}MidBad`, `${EX}LeafBad`]);
    expect(report.downstream[1].chain).toEqual([`${EX}LeafBad`, `${EX}MidBad`, `${EX}RootBad`]);
  });

  it('still resolves the root cause from path evidence when findings are truncated', () => {
    const report = clusterDiagnosticUnsatFindings([
      {
        check: 'unsatisfiable-class',
        focus: { type: 'uri', value: `${EX}LeafBad` },
        evidence: {
          path: [
            { type: 'uri', value: `${EX}LeafBad` },
            { type: 'uri', value: `${EX}RootBad` },
            { type: 'uri', value: OWL_NOTHING },
          ],
        },
      },
    ]);

    expect(report.roots.map((r) => r.iri)).toEqual([`${EX}RootBad`]);
    expect(report.downstream.map((d) => d.iri)).toEqual([`${EX}LeafBad`]);
  });

  it('withholds clustering for 2-node [Child, owl:Nothing] + [Root, owl:Nothing] shortcuts under materialized diagnostics (P1-3b)', () => {
    const shortcutFindings = [
      {
        check: 'unsatisfiable-class',
        focus: { type: 'uri' as const, value: `${EX}Child` },
        basis: 'uses-inferences' as const,
        evidence: {
          path: [
            { type: 'uri' as const, value: `${EX}Child` },
            { type: 'uri' as const, value: OWL_NOTHING },
          ],
        },
      },
      {
        check: 'unsatisfiable-class',
        focus: { type: 'uri' as const, value: `${EX}Root` },
        basis: 'uses-inferences' as const,
        evidence: {
          path: [
            { type: 'uri' as const, value: `${EX}Root` },
            { type: 'uri' as const, value: OWL_NOTHING },
          ],
        },
      },
    ];

    const withFlag = clusterDiagnosticUnsatFindings(shortcutFindings, {
      inferencesIncluded: true,
    });
    expect(withFlag.clustered).toBe(false);
    expect(withFlag.total).toBe(2);
    expect(withFlag.roots).toEqual([]);
    expect(withFlag.downstream).toEqual([]);
    expect(withFlag.unclustered).toEqual([`${EX}Child`, `${EX}Root`]);
    expect(withFlag.unclusteredReason).toContain('materialized inferences');

    // Even when `options` is omitted, `basis: 'uses-inferences'` still withholds clustering.
    const inferredBasis = clusterDiagnosticUnsatFindings(shortcutFindings);
    expect(inferredBasis.clustered).toBe(false);
    expect(inferredBasis.roots).toEqual([]);
    expect(inferredBasis.unclustered).toEqual([`${EX}Child`, `${EX}Root`]);

    // Unverified 2-node shortcuts without `inferencesIncluded: false` also withhold clustering.
    const unknownScope = clusterDiagnosticUnsatFindings(
      shortcutFindings.map(({ basis: _basis, ...rest }) => rest),
    );
    expect(unknownScope.clustered).toBe(false);
    expect(unknownScope.roots).toEqual([]);
    expect(unknownScope.unclustered).toEqual([`${EX}Child`, `${EX}Root`]);

    // Explicitly asserted-only diagnostics (`inferencesIncluded: false`, `basis: 'asserted'`)
    // may still report genuinely direct asserted roots.
    const assertedOnly = clusterDiagnosticUnsatFindings(
      shortcutFindings.map((f) => ({ ...f, basis: 'asserted' as const })),
      { inferencesIncluded: false },
    );
    expect(assertedOnly.clustered).toBe(true);
    expect(assertedOnly.roots.map((r) => r.iri)).toEqual([`${EX}Child`, `${EX}Root`]);
  });
});

describe('class justification scope and error formatting (P1-2)', () => {
  it('builds explicit justification inputs and scope notices matching ontology graph and imports', () => {
    expect(buildClassJustificationInputs(null, true)).toEqual({
      dataGraphs: ['default'],
      imports: 'dataset',
    });
    expect(buildClassJustificationInputs('http://example.org/ont', false)).toEqual({
      dataGraphs: ['http://example.org/ont'],
      imports: 'none',
    });
    const notice = classJustificationScopeNotice('dl', 'http://example.org/ont', true);
    expect(notice).toContain('OWL 2 RL');
    expect(notice).toContain('http://example.org/ont');
    expect(notice).toContain('OWL DL');
  });

  it('translates no-recorded-materialization 4xx errors into a clear RL justification message', () => {
    const err = new ApiError(
      400,
      'entailment analysis needs an explicit program or a recorded materialization',
    );
    const formatted = formatJustificationError(err);
    expect(formatted).toContain('recorded materialization');
    expect(formatted).toContain('OWL 2 RL');
  });
});

describe('mergeHierarchyDiff', () => {
  it('renders counts for a large equivalence node without enumerating its peers per badge', () => {
    const classes = Array.from({ length: 5000 }, (_, i) => 'urn:c' + i);
    const d = mergeHierarchyDiff({
      mode: 'diff',
      assertedParents: new Map(),
      classification: {
        nodes: [{ node: 1, classes, parents: [], parentClasses: [], children: 0 }],
        unsatisfiable: [],
      },
    });
    const meta = d.meta.get(classes[0])!;
    expect(meta.equivalents).toEqual(classes.slice(1));
    Object.defineProperty(meta, 'equivalents', {
      get() {
        throw new Error('peer list read while rendering a badge');
      },
    });
    expect(diffNodeBadge(meta, 'diff').text).toBe('≡ 5000');
  });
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
    const whale = merged.meta.get(`${EX}Whale`);
    expect(diffNodeBadge(whale, 'diff', 'asserted').text).not.toContain('inferred');
    expect(diffNodeBadge(whale, 'diff', 'inferred').text).toContain('inferred');
    expect(diffNodeBadge(whale, 'diff', 'unknown').text).toContain('uncompared');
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

  it('treats unloaded asserted subtrees as unknown rather than +inferred and withholds partial unsat clustering (P1-3)', () => {
    // Only the top-level roots (`Animal`, `LeafRoot`) were loaded; `Animal` is not expanded.
    const partialAsserted = new Map<string, string[]>([
      [`${EX}Animal`, []],
      [`${EX}LeafRoot`, []],
    ]);
    // `LeafRoot` has 0 asserted children (so its child list IS known), whereas `Animal` is unloaded.
    const loadedParents = new Set<string>([`${EX}LeafRoot`]);
    const partialClassification: Pick<Classification, 'nodes' | 'unsatisfiable' | 'incomplete'> = {
      nodes: [
        { node: 0, classes: [OWL_THING], parents: [], parentClasses: [], children: 2 },
        {
          node: 1,
          classes: [`${EX}Animal`],
          parents: [0],
          parentClasses: [OWL_THING],
          children: 1,
        },
        {
          node: 2,
          classes: [`${EX}Mammal`],
          parents: [1],
          parentClasses: [`${EX}Animal`],
          children: 0,
        },
        {
          node: 3,
          classes: [`${EX}LeafRoot`],
          parents: [0],
          parentClasses: [OWL_THING],
          children: 1,
        },
        {
          node: 4,
          classes: [`${EX}InferredChild`],
          parents: [3],
          parentClasses: [`${EX}LeafRoot`],
          children: 0,
        },
      ],
      unsatisfiable: [`${EX}BadRoot`, `${EX}BadChild`],
      incomplete: [],
    };

    const merged = mergeHierarchyDiff({
      mode: 'diff',
      assertedParents: partialAsserted,
      assertedChildrenLoaded: loadedParents,
      assertedComplete: false,
      classification: partialClassification,
    });

    // `Animal -> Mammal` is under an unloaded subtree -> unknown, NOT inferred!
    expect(merged.edgeOrigin.get(edgeKey(`${EX}Animal`, `${EX}Mammal`))).toBe('unknown');
    expect(merged.meta.get(`${EX}Mammal`)?.newParents).toEqual([]);
    expect(merged.meta.get(`${EX}Mammal`)?.uncomparedParents).toEqual([`${EX}Animal`]);
    expect(diffNodeBadge(merged.meta.get(`${EX}Mammal`), 'diff').text).toBeNull();

    // `LeafRoot -> InferredChild` has `LeafRoot` fully loaded -> confirmed inferred!
    expect(merged.edgeOrigin.get(edgeKey(`${EX}LeafRoot`, `${EX}InferredChild`))).toBe('inferred');
    expect(merged.meta.get(`${EX}InferredChild`)?.newParents).toEqual([`${EX}LeafRoot`]);
    expect(merged.stats.newInferredEdges).toBe(1);
    expect(merged.stats.uncomparedInferredEdges).toBe(1);

    // Unsat clustering is withheld rather than falsely reporting both BadRoot and BadChild as roots.
    expect(merged.unsatReport.clustered).toBe(false);
    expect(merged.unsatReport.total).toBe(2);
    expect(merged.unsatReport.roots).toEqual([]);
    expect(merged.unsatReport.unclustered).toEqual([`${EX}BadChild`, `${EX}BadRoot`]);
    expect(merged.meta.get(`${EX}BadChild`)?.unsatRole).toBeNull();
    expect(diffNodeBadge(merged.meta.get(`${EX}BadChild`), 'diff').text).toBe('Unsat');
  });

  it('preserves disconnected 2-class cycles as cycle roots alongside an independent root (P1-4)', () => {
    const cycleAsserted = new Map<string, string[]>([
      [`${EX}C`, []],
      [`${EX}A`, [`${EX}B`]],
      [`${EX}B`, [`${EX}A`]],
      [`${EX}0ChildOfB`, [`${EX}B`]],
    ]);

    const merged = mergeHierarchyDiff({
      mode: 'asserted',
      assertedParents: cycleAsserted,
      classification: null,
    });

    // Both independent root `C` and deterministic cycle seed `A` must be roots.
    expect(merged.roots).toEqual([`${EX}A`, `${EX}C`]);
    // Every class in the cycle and its descendant must be reachable from `roots`.
    const reachable = new Set<string>();
    const queue = [...merged.roots];
    for (const r of merged.roots) reachable.add(r);
    while (queue.length) {
      const cur = queue.shift()!;
      for (const kid of merged.children.get(cur) ?? []) {
        if (!reachable.has(kid)) {
          reachable.add(kid);
          queue.push(kid);
        }
      }
    }
    expect(reachable).toEqual(new Set([`${EX}A`, `${EX}B`, `${EX}C`, `${EX}0ChildOfB`]));
  });

  it('never marks a root traversal as dataset-complete so unseen cycles stay unknown and unclustered (P1-3a)', () => {
    // Full unclipped root traversal from the browse endpoint: only `VisibleRoot` (0 children)
    // is returned, while a disconnected cycle `CycA <-> CycB` and unseen unsatisfiable classes
    // exist in the dataset and appear in OWL classification.
    const cov = collectAssertedLevelCoverage({
      levels: { '': [`${EX}VisibleRoot`], [`${EX}VisibleRoot`]: [] },
      counts: { [`${EX}VisibleRoot`]: 0 },
      clipped: {},
    });

    expect(cov.complete).toBe(false);
    expect(cov.loadedParents.has(`${EX}VisibleRoot`)).toBe(true);
    expect(cov.loadedParents.has(`${EX}CycA`)).toBe(false);

    const merged = mergeHierarchyDiff({
      mode: 'diff',
      assertedParents: cov.parents,
      assertedChildrenLoaded: cov.loadedParents,
      assertedParentsKnown: cov.knownChildren,
      assertedComplete: cov.complete,
      classification: {
        nodes: [
          { node: 0, classes: [OWL_THING], parents: [], parentClasses: [], children: 2 },
          {
            node: 1,
            classes: [`${EX}VisibleRoot`],
            parents: [0],
            parentClasses: [OWL_THING],
            children: 1,
          },
          {
            node: 2,
            classes: [`${EX}NewChild`],
            parents: [1],
            parentClasses: [`${EX}VisibleRoot`],
            children: 0,
          },
          {
            node: 3,
            classes: [`${EX}CycA`],
            parents: [0],
            parentClasses: [OWL_THING],
            children: 1,
          },
          {
            node: 4,
            classes: [`${EX}CycB`],
            parents: [3],
            parentClasses: [`${EX}CycA`],
            children: 0,
          },
        ],
        unsatisfiable: [`${EX}HiddenRoot`, `${EX}HiddenChild`],
        incomplete: [],
      },
    });

    // Loaded parent (`VisibleRoot`) still accurately marks its new inferred child.
    expect(merged.edgeOrigin.get(edgeKey(`${EX}VisibleRoot`, `${EX}NewChild`))).toBe('inferred');
    // Unseen parent (`CycA`) stays `'unknown'` rather than falsely `+inferred`.
    expect(merged.edgeOrigin.get(edgeKey(`${EX}CycA`, `${EX}CycB`))).toBe('unknown');
    expect(merged.meta.get(`${EX}CycB`)?.newParents).toEqual([]);
    expect(merged.meta.get(`${EX}CycB`)?.uncomparedParents).toEqual([`${EX}CycA`]);
    // Unseen unsatisfiable classes stay unclustered rather than falsely promoted to roots.
    expect(merged.unsatReport.clustered).toBe(false);
    expect(merged.unsatReport.roots).toEqual([]);
    expect(merged.unsatReport.unclustered).toEqual([`${EX}HiddenChild`, `${EX}HiddenRoot`]);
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

  it('never claims isQlRewrite when reasoning is off or only dataset owlQl metadata exists (P1-6)', () => {
    const bgpWithUnionText =
      '(bgp (triple ?s <http://example.org/union> "union of Union sets") (triple ?s ex:union ?union))';

    const offInfo = extractQlRewriteInfo({
      reasoning: false,
      explain: {
        algebra: bgpWithUnionText,
        plan: {
          operator: 'Bgp',
          description: 'triple scan',
          columns: ['s'],
          sortedOn: [],
          estimatedRows: 5,
          estimatedCost: 1,
          actualRows: 5,
          timeMs: 0.5,
          cached: false,
          children: [],
        },
      },
      owlQl: { axioms: 40, outsideCount: 0, checkedAt: 9 },
      profile: 'owl-ql',
    });

    expect(offInfo.isQlRewrite).toBe(false);
    expect(offInfo.hasReasoningOps).toBe(false);
    expect(offInfo.unionCount).toBe(0);
    expect(offInfo.totalBranches).toBe(0);

    // Dataset metadata alone with no Reason/Rewrite operator or Sparkles-Reasoning header
    const metadataOnly = extractQlRewriteInfo({
      explain: {
        algebra: bgpWithUnionText,
        plan: {
          operator: 'Bgp',
          description: 'triple scan',
          columns: ['s'],
          sortedOn: [],
          estimatedRows: 5,
          estimatedCost: 1,
          actualRows: 5,
          timeMs: 0.5,
          cached: false,
          children: [],
        },
      },
      owlQl: { axioms: 40, outsideCount: 0, checkedAt: 9 },
      profile: 'owl-ql',
    });

    expect(metadataOnly.isQlRewrite).toBe(false);
    expect(metadataOnly.hasReasoningOps).toBe(false);
    expect(metadataOnly.unionCount).toBe(0);
  });

  it('counts union operators structurally without matching string literals or IRIs (P1-6)', () => {
    expect(
      countUnionsInAlgebra(
        '(bgp (triple ?s <http://example.org/union> "(union a b)") (triple ?s ex:label """Union"""))',
      ),
    ).toBe(0);
    expect(
      countUnionsInAlgebra(
        '(project (?s) (union (Union (bgp (triple ?s <http://example.org/union> "union")) (bgp (triple ?s ex:a ?o))) (bgp (triple ?s ex:b ?o))))',
      ),
    ).toBe(2);
    expect(
      countUnionsInAlgebra({
        op: 'union',
        left: { op: 'bgp', predicate: 'http://example.org/union', label: 'union' },
        right: { op: 'bgp', value: 'Union' },
      }),
    ).toBe(1);
  });

  it('does not treat SSE < and <= comparison operators as IRI openers before (union ...) (P1-6)', () => {
    const ltSse =
      '(join (filter (< ?x 5) (union (bgp (triple ?x <http://example.org/a> ?o)) (bgp (triple ?x <http://example.org/b> ?o)))) (filter (> ?y 1) (bgp (triple ?y ex:p ?z))))';
    expect(countUnionsInAlgebra(ltSse)).toBe(1);

    const lteSse =
      '(filter (<= ?x 5) (union (union (bgp (triple ?x ex:a ?o)) (bgp (triple ?x <http://example.org/union> ?o))) (bgp (triple ?x ex:c ?o))))';
    expect(countUnionsInAlgebra(lteSse)).toBe(2);

    const qlInfo = extractQlRewriteInfo({
      explain: {
        algebra: lteSse,
        plan: {
          operator: 'Rewrite',
          description: 'OWL 2 QL UCQ rewriting',
          columns: ['x', 'o'],
          sortedOn: [],
          estimatedRows: 10,
          estimatedCost: 1,
          actualRows: 10,
          timeMs: 1.2,
          cached: false,
          children: [],
        },
      },
      profile: 'owl-ql',
    });
    expect(qlInfo.unionCount).toBe(2);
    expect(qlInfo.totalBranches).toBe(3);
  });

  it('scans valid IRIREFs containing apostrophes before (union ...) without starting a string literal (P1-6)', () => {
    const sseWithApostropheIri =
      "(join (bgp (triple ?s <http://example.org/o'brien> ?x)) (union (bgp (triple ?s ex:a ?o)) (bgp (triple ?s ex:b ?o))))";
    expect(countUnionsInAlgebra(sseWithApostropheIri)).toBe(1);

    const qlInfo = extractQlRewriteInfo({
      explain: {
        algebra: sseWithApostropheIri,
        plan: {
          operator: 'Rewrite',
          description: 'OWL 2 QL UCQ rewriting',
          columns: ['s', 'o'],
          sortedOn: [],
          estimatedRows: 10,
          estimatedCost: 1,
          actualRows: 10,
          timeMs: 1.0,
          cached: false,
          children: [],
        },
      },
      profile: 'owl-ql',
    });
    expect(qlInfo.unionCount).toBe(1);
    expect(qlInfo.totalBranches).toBe(2);
  });
});

describe('compareReasoningRuns and snapshot keying (P1-7)', () => {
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

  it('keys snapshots by (tabId, dataset, branch, revision, queryText, limit) so data or limit changes are never misattributed to reasoning', () => {
    const baseScope = {
      tabId: 'tab-1',
      dataset: 'uni',
      branch: null,
      revision: 'commit:10',
      queryText: 'SELECT ?s WHERE { ?s a ex:Student }',
      limit: 1_000,
    };
    let store: Record<string, ReasoningSnapshotEntry> = {};
    store = upsertReasoningSnapshot(store, baseScope, true, {
      mode: 'false',
      profile: '',
      label: 'Off',
      rows: 10,
      elapsedMs: 2.0,
    });
    store = upsertReasoningSnapshot(store, baseScope, false, {
      mode: 'demand',
      profile: 'owl-ql',
      label: 'demand (owl-ql)',
      rows: 18,
      elapsedMs: 3.5,
    });

    // Exact same scope matches
    const same = lookupReasoningComparison(store, baseScope);
    expect(same?.rowDelta).toBe(8);

    // Different dataset, branch, commit/revision, queryText, limit, or tabId must NOT match
    expect(lookupReasoningComparison(store, { ...baseScope, dataset: 'other' })).toBeNull();
    expect(lookupReasoningComparison(store, { ...baseScope, branch: 'dev' })).toBeNull();
    expect(lookupReasoningComparison(store, { ...baseScope, revision: 'commit:11' })).toBeNull();
    expect(
      lookupReasoningComparison(store, { ...baseScope, queryText: 'SELECT ?s WHERE { ?s ?p ?o }' }),
    ).toBeNull();
    expect(lookupReasoningComparison(store, { ...baseScope, limit: 10_000 })).toBeNull();
    expect(lookupReasoningComparison(store, { ...baseScope, tabId: 'tab-2' })).toBeNull();

    // Distinct row limits produce distinct snapshot keys (prevents false +900 rows delta).
    expect(reasoningSnapshotKey({ ...baseScope, limit: 1_000 })).not.toBe(
      reasoningSnapshotKey({ ...baseScope, limit: 10_000 }),
    );

    // Recording a reasoned run at commit:11 clears the stale commit:10 Off baseline
    const nextScope = { ...baseScope, revision: 'commit:11' };
    store = upsertReasoningSnapshot(store, nextScope, false, {
      mode: 'demand',
      profile: 'owl-ql',
      label: 'demand (owl-ql)',
      rows: 25,
      elapsedMs: 4.0,
    });
    expect(lookupReasoningComparison(store, nextScope)).toBeNull();
    expect(reasoningSnapshotKey(baseScope)).not.toBe(reasoningSnapshotKey(nextScope));

    // Revision extraction prefers meta.commit, then at.commit, then at.selector, then fallbackAt
    expect(snapshotRevisionOf({ meta: { commit: 42 } as never })).toBe('commit:42');
    expect(
      snapshotRevisionOf({
        meta: {} as never,
        at: { commit: 19, head: 20, selector: '19', historical: true, datetime: null },
      }),
    ).toBe('commit:19');
    expect(snapshotRevisionOf(null, 'snapshot:v1')).toBe('at:snapshot:v1');
    expect(snapshotRevisionOf(null, '')).toBe('head');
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

  it('folds connected owl:sameAs clusters into representative nodes and restores original edge IDs/endpoints on unfold (P1-5)', () => {
    const collapsed = processSameAsGraph(nodes, edges, true);
    expect(collapsed.nodes).toHaveLength(2);
    const rep = collapsed.nodes.find((n) => n.id === '<urn:a>');
    expect(rep?.sameAsCount).toBe(3);
    expect(rep?.label).toBe('Alice (≡ 3)');
    expect(collapsed.edges).toHaveLength(1);
    expect(collapsed.edges[0].source).toBe('<urn:a>');
    expect(collapsed.edges[0].target).toBe('<urn:b>');
    // Edge `e3` was remapped from `<urn:a2>` to `<urn:a>`, so it gets a distinct folded ID
    // and never collides with the unfolded edge in Cytoscape.
    expect(collapsed.edges[0].id).not.toBe('e3');
    expect(collapsed.edges[0].id).toContain('sameas-folded:');

    // Unfolding restores every edge back to its true original member node and ID.
    const unfolded = processSameAsGraph(nodes, edges, false);
    const e3 = unfolded.edges.find((e) => e.id === 'e3');
    const e4 = unfolded.edges.find((e) => e.id === 'e4');
    expect(e3?.source).toBe('<urn:a2>');
    expect(e3?.target).toBe('<urn:b>');
    expect(e4?.source).toBe('<urn:a>');
    expect(e4?.target).toBe('<urn:b>');
  });

  it('matches only exact owl:sameAs IRI and never non-OWL predicates labelled sameAs (P1-5)', () => {
    expect(
      isSameAsPredicate({
        label: 'sameAs',
        title: 'http://schema.org/sameAs',
        triple: [
          { type: 'uri', value: 'urn:a' },
          { type: 'uri', value: 'http://schema.org/sameAs' },
          { type: 'uri', value: 'urn:a2' },
        ],
      }),
    ).toBe(false);
    expect(
      isSameAsPredicate({
        label: 'owl:sameAs',
        triple: [
          { type: 'uri', value: 'urn:a' },
          { type: 'uri', value: 'http://example.org/sameAs' },
          { type: 'uri', value: 'urn:a2' },
        ],
      }),
    ).toBe(false);
    expect(isSameAsPredicate({ label: 'sameAs' })).toBe(false);
    expect(isSameAsPredicate({ label: 'schema:sameAs' })).toBe(false);
    expect(isSameAsPredicate({ label: 'owl:sameAs', title: 'http://example.org/sameAs' })).toBe(
      false,
    );
    expect(isSameAsPredicate({ label: 'owl:sameAs' })).toBe(true);
    expect(isSameAsPredicate({ label: 'same', title: OWL_SAME_AS })).toBe(true);
    expect(isSameAsPredicate({ label: 'same', title: `<${OWL_SAME_AS}>` })).toBe(true);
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
