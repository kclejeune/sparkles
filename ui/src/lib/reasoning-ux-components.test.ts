import { describe, expect, it } from 'vitest';
import { render } from 'svelte/server';
import UnsatDebugger from './components/UnsatDebugger.svelte';
import WhyDrawer from './components/WhyDrawer.svelte';
import QlRewriteInspector from './components/QlRewriteInspector.svelte';
import ReasoningTelemetry from './components/ReasoningTelemetry.svelte';
import {
  clusterUnsatisfiableClasses,
  extractQlRewriteInfo,
  RDFS_SUBCLASS_OF,
} from './reasoning-ux';
import type { Classification } from './ontology';

const EX = 'http://example.org/';

describe('Reasoning UX Wave 1 components (SSR)', () => {
  it('renders UnsatDebugger with root causes vs propagated count and Why? action', () => {
    const report = clusterUnsatisfiableClasses(
      [`${EX}RootBad`, `${EX}ChildBad`, `${EX}GrandChildBad`],
      new Map([
        [`${EX}ChildBad`, [`${EX}RootBad`]],
        [`${EX}GrandChildBad`, [`${EX}ChildBad`]],
      ]),
    );
    const { body } = render(UnsatDebugger, {
      props: {
        report,
        prefixes: { ex: EX },
        onopen: () => {},
        onjustify: () => {},
      },
    });
    expect(body).toContain('Unsatisfiability debugger');
    expect(body).toContain('1 hierarchy root');
    expect(body).toContain('2 propagated');
    expect(body).toContain('ex:RootBad');
    expect(body).toContain('above 2 subclasses');
    expect(body).toContain('Why?');
  });

  it('renders UnsatDebugger in unclustered mode without false root-cause counts (P1-3)', () => {
    const { body } = render(UnsatDebugger, {
      props: {
        report: {
          total: 2,
          clustered: false,
          unclustered: [`${EX}BadA`, `${EX}BadB`],
          roots: [],
          downstream: [],
          roleOf: new Map(),
          causesOf: new Map(),
        },
        prefixes: { ex: EX },
        onopen: () => {},
        onjustify: () => {},
      },
    });
    expect(body).toContain('data-testid="unsat-unclustered-count"');
    expect(body).toContain('2 unsatisfiable');
    expect(body).not.toContain('data-testid="unsat-root-count"');
    expect(body).toContain('asserted hierarchy is incomplete');
    expect(body).toContain('ex:BadA');

    // Custom unclusteredReason (e.g. materialized diagnostics shortcuts) is rendered verbatim.
    const { body: matBody } = render(UnsatDebugger, {
      props: {
        report: {
          total: 2,
          clustered: false,
          unclustered: [`${EX}Child`, `${EX}Root`],
          unclusteredReason:
            'Root-cause clustering is withheld when materialized inferences are included.',
          roots: [],
          downstream: [],
          roleOf: new Map(),
          causesOf: new Map(),
        },
        prefixes: { ex: EX },
        onopen: () => {},
        onjustify: () => {},
      },
    });
    expect(matBody).toContain('withheld when materialized inferences are included');
    expect(matBody).not.toContain('Expand the asserted tree');
  });

  it('renders WhyDrawer for triple derivations, unsatisfiable classes, and owl:sameAs clusters', () => {
    const tripleRes = render(WhyDrawer, {
      props: {
        ds: 'uni',
        prefixes: { ex: EX },
        target: {
          kind: 'triple',
          badge: 'Inferred SubClassOf',
          triple: {
            s: { type: 'uri', value: `${EX}Whale` },
            p: { type: 'uri', value: RDFS_SUBCLASS_OF },
            o: { type: 'uri', value: `${EX}Mammal` },
          },
        },
        onclose: () => {},
      },
    });
    expect(tripleRes.body).toContain('data-testid="why-drawer"');
    expect(tripleRes.body).toContain('Inferred SubClassOf');
    expect(tripleRes.body).toContain('Why is this inferred?');

    const classRes = render(WhyDrawer, {
      props: {
        ds: 'uni',
        prefixes: { ex: EX },
        target: {
          kind: 'class',
          classIri: `${EX}RootBad`,
          commit: 12,
          profile: 'owl-rl',
          scopeNotice: 'Justification runs under OWL 2 RL on the default graph.',
          title: 'Root unsatisfiable class justification',
        },
        onclose: () => {},
      },
    });
    expect(classRes.body).toContain('Root unsatisfiable class justification');
    expect(classRes.body).toContain('Unsatisfiable');
    expect(classRes.body).toContain('ex:RootBad');
    expect(classRes.body).toContain('Justification runs under OWL 2 RL');

    const sameAsRes = render(WhyDrawer, {
      props: {
        ds: 'uni',
        prefixes: { ex: EX },
        target: {
          kind: 'sameAs',
          subject: `${EX}Alice`,
          object: `${EX}AliceAlias`,
          cluster: [`${EX}Alice`, `${EX}AliceAlias`, `${EX}Alice3`],
        },
        onclose: () => {},
      },
    });
    expect(sameAsRes.body).toContain('Why are these owl:sameAs?');
    expect(sameAsRes.body).toContain('Cluster (3 equivalent IRIs)');
  });

  it('renders QlRewriteInspector with branch count, derivation badge, and rewritten algebra', () => {
    const summary = extractQlRewriteInfo({
      explain: {
        algebra: '(union (bgp (?x a ex:Prof)) (bgp (?x ex:teaches ?y)))',
        plan: {
          operator: 'Rewrite',
          description: 'OWL 2 QL UCQ rewriting',
          columns: ['x', 'y'],
          sortedOn: [],
          estimatedRows: 5,
          estimatedCost: 1,
          actualRows: 5,
          cached: false,
          counters: { branches: 3 },
          timeMs: 2.1,
          children: [],
        },
      },
      derivation: { mode: 'demand', derived: 42, tables: 2, cached: 1 },
      owlQl: { axioms: 15, outsideCount: 1, checkedAt: 3 },
      profile: 'owl-ql',
    });

    const { body } = render(QlRewriteInspector, {
      props: {
        summary,
        initialOpen: true,
      },
    });
    expect(body).toContain('QL Rewrite Inspector');
    expect(body).toContain('OWL 2 QL');
    expect(body).toContain('3 branches');
    expect(body).toContain('42 derived');
    expect(body).toContain('1 outside QL');
    expect(body).toContain('Rewritten algebra');
  });

  it('renders ReasoningTelemetry with completeness badge, stage breakdown, and reason_ms', () => {
    const classification: Classification = {
      commit: 4,
      tier: 'horn',
      consistent: true,
      consistency: 'consistent',
      complete: true,
      completeForTaken: true,
      partial: false,
      classes: 50,
      nodeCount: 48,
      unsatisfiableCount: 0,
      unsatisfiable: [],
      excludedCount: 0,
      excluded: [],
      nodes: [],
      stats: {
        incremental: false,
        indexMs: 3,
        saturationMs: 12,
        taxonomyMs: 5,
        coverageMs: 0,
        contexts: 50,
        conclusions: 210,
        threads: 2,
      },
    };
    const { body } = render(ReasoningTelemetry, {
      props: {
        classification,
      },
    });
    expect(body).toContain('Sound &amp; Complete');
    expect(body).toContain('HORN');
    expect(body).toContain('reason_ms:');
    expect(body).toContain('20.0 ms');
    expect(body).toContain('Saturation');
  });
});
