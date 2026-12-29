import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { ShexReport, SupportFact, Term } from './api';
import DiagnosticsPanel from './components/DiagnosticsPanel.svelte';
import JustificationPanel from './components/JustificationPanel.svelte';
import ProofFlowDiagram from './components/ProofFlowDiagram.svelte';
import ProofTree from './components/ProofTree.svelte';
import ShexResults from './components/ShexResults.svelte';
import ValidationTraceStrip from './components/ValidationTraceStrip.svelte';
import WhyNotPanel from './components/WhyNotPanel.svelte';
import WhyPanel from './components/WhyPanel.svelte';
import { iriForm } from './iri-form.svelte';
import {
  buildDerivationFlow,
  buildJustificationFlow,
  computeActivePath,
  fitFlowGraph,
  flowToMermaid,
  layoutFlowGraph,
  wrapLabel,
} from './proof-flow';
import { RDF_TYPE, WELL_KNOWN } from './rdf';
import { shaclTraceAbsence } from './shacl';
import { fromShacl, fromShex, overlayTraceGuidance } from './validation-overlay';
import type { Derivation, WhyTriple } from './why';

const EX = 'http://example.org/';
const prefixes = { ex: EX };
const SUB = WELL_KNOWN.rdfs + 'subClassOf';
const iri = (v: string): Term => ({ type: 'uri', value: v.includes(':') ? v : EX + v });
const t = (s: string, p: string, o: string): WhyTriple => ({ s: iri(s), p: iri(p), o: iri(o) });

let nextId = 0;
const leaf = (triple: WhyTriple, over: Partial<Derivation> = {}): Derivation => ({
  id: ++nextId,
  triple,
  kind: 'asserted',
  depth: 0,
  graph: 'default',
  ...over,
});
const sco = (who: string, from: string, to: string, premise: Derivation): Derivation => ({
  id: ++nextId,
  triple: t(who, RDF_TYPE, to),
  kind: 'derived',
  depth: premise.depth + 1,
  rule: { name: 'cax-sco', profile: 'owl-rl', owl2rl: 'cax-sco' },
  premises: [leaf(t(from, SUB, to), { graph: `${EX}ontology` }), premise],
});

const chain = () =>
  sco('tom', 'Mammal', 'Animal', sco('tom', 'Cat', 'Mammal', leaf(t('tom', RDF_TYPE, 'Cat'))));

const target = document.body;
let component: object | undefined;

beforeEach(() => {
  nextId = 0;
  iriForm.setRaw(false);
});

afterEach(async () => {
  if (component) await unmount(component);
  component = undefined;
  iriForm.setRaw(false);
  target.innerHTML = '';
  vi.unstubAllGlobals();
});

const text = (el: Element | null | undefined) => el?.textContent?.replace(/\s+/g, ' ').trim() ?? '';

function clickButton(label: string) {
  const btn = [...target.querySelectorAll<HTMLButtonElement>('button')].find(
    (b) => text(b) === label,
  );
  expect(btn, `button "${label}"`).toBeDefined();
  btn!.click();
  flushSync();
}

function chooseSyntax(label: string) {
  const option = [...target.querySelectorAll('label')].find((l) => text(l) === label);
  expect(option, `syntax "${label}"`).toBeDefined();
  option!.querySelector<HTMLInputElement>('input')!.click();
  flushSync();
}

it('toggles ProofTree between Tree and interactive Flow DAG views', () => {
  component = mount(ProofTree, { target, props: { tree: chain(), prefixes } });
  flushSync();

  expect(target.querySelector('ul[aria-label="Derivation"]')).not.toBeNull();
  expect(target.querySelector('[data-testid="proof-flow"]')).toBeNull();

  clickButton('Flow');
  expect(target.querySelector('ul[aria-label="Derivation"]')).toBeNull();
  const flow = target.querySelector('[data-testid="proof-flow"]')!;
  expect(flow).not.toBeNull();
  const svg = flow.querySelector('svg[role="group"]')!;
  expect(svg).not.toBeNull();
  expect(flow.querySelector('svg[role="img"]')).toBeNull();
  expect(svg.getAttribute('aria-label')).toContain('Proof flow for tom is an Animal');
  expect(flow.querySelectorAll('[data-node-kind="asserted"]')).toHaveLength(3);
  expect(flow.querySelectorAll('[data-node-kind="rule"]')).toHaveLength(2);
  expect(flow.querySelectorAll('[data-node-kind="conclusion"]')).toHaveLength(1);

  clickButton('Tree');
  expect(target.querySelector('ul[aria-label="Derivation"]')).not.toBeNull();
  expect(target.querySelector('[data-testid="proof-flow"]')).toBeNull();
});

it('updates SVG flow node labels when switching Plain, Manchester, and Raw RDF syntax', () => {
  component = mount(ProofTree, { target, props: { tree: chain(), prefixes, view: 'flow' } });
  flushSync();

  const conclusionText = () =>
    text(target.querySelector('[data-node-kind="conclusion"] .node-label'));
  expect(conclusionText()).toBe('tom is an Animal');

  chooseSyntax('Manchester');
  expect(conclusionText()).toBe('ex:tom Type ex:Animal');

  chooseSyntax('Raw RDF');
  expect(target.querySelector('[data-testid="proof-flow"]')?.getAttribute('data-syntax')).toBe(
    'raw',
  );
  expect(text(target.querySelector('[data-node-kind="conclusion"]'))).toContain('<http://example');

  chooseSyntax('Plain');
  expect(conclusionText()).toBe('tom is an Animal');
});

it('renders dashed missing nodes and dashed edges for --why-not hypotheses', async () => {
  const missingFact = t('tom', RDF_TYPE, 'Cat');
  const missingLeaf = leaf(missingFact, { missing: true, graph: undefined });
  const hypothesisTree = sco('tom', 'Cat', 'Animal', missingLeaf);

  vi.stubGlobal(
    'fetch',
    vi.fn(async () =>
      Response.json({
        mode: 'whyNot',
        entailed: false,
        commit: 5,
        complete: true,
        rules: [],
        hypotheses: [
          {
            missing: [missingFact],
            placeholders: [],
            tree: hypothesisTree,
            inconsistent: false,
          },
        ],
      }),
    ),
  );

  component = mount(WhyNotPanel, {
    target,
    props: { ds: 'org', subject: iri('tom'), prefixes },
  });
  flushSync();

  const valInput = target.querySelector<HTMLInputElement>('input[aria-label="Why not value"]')!;
  valInput.value = 'ex:Animal';
  valInput.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
  target
    .querySelector('form')!
    .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));

  await vi.waitFor(() => {
    flushSync();
    expect(target.querySelector('[data-testid="proof-view-toggle"]')).not.toBeNull();
  });

  clickButton('Flow');
  const missingNodes = target.querySelectorAll('[data-node-kind="missing"]');
  expect(missingNodes).toHaveLength(1);
  expect(missingNodes[0].classList.contains('dashed')).toBe(true);
  expect(text(missingNodes[0])).toContain('? missing');
  const dashedEdges = target.querySelectorAll('.flow-edge.dashed');
  expect(dashedEdges.length).toBeGreaterThanOrEqual(1);
});

it('highlights ancestor and descendant paths on hover, focus, and keyboard pin', () => {
  // Branching tree: two asserted premises feed into rule R -> conclusion C
  const leftLeaf = leaf(t('Cat', SUB, 'Animal'), { graph: `${EX}ontology` });
  const rightLeaf = leaf(t('tom', RDF_TYPE, 'Cat'));
  const tree: Derivation = {
    id: 99,
    triple: t('tom', RDF_TYPE, 'Animal'),
    kind: 'derived',
    depth: 1,
    rule: { name: 'cax-sco', profile: 'owl-rl' },
    premises: [leftLeaf, rightLeaf],
  };

  component = mount(ProofFlowDiagram, {
    target,
    props: { tree, syntax: 'plain', prefixes },
  });
  flushSync();

  const assertedNodes = [...target.querySelectorAll<SVGGElement>('[data-node-kind="asserted"]')];
  expect(assertedNodes).toHaveLength(2);
  const firstLeaf = assertedNodes[0];
  const secondLeaf = assertedNodes[1];
  const conclusion = target.querySelector<SVGGElement>('[data-node-kind="conclusion"]')!;

  // Focus first asserted leaf: first leaf + rule + conclusion are active; sibling leaf is dimmed.
  firstLeaf.dispatchEvent(new FocusEvent('focus'));
  flushSync();
  expect(firstLeaf.classList.contains('active')).toBe(true);
  expect(conclusion.classList.contains('active')).toBe(true);
  expect(secondLeaf.classList.contains('dimmed')).toBe(true);

  // Pin via Enter, blur, and verify highlight remains active until Escape clears it.
  firstLeaf.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  firstLeaf.dispatchEvent(new FocusEvent('blur'));
  flushSync();
  expect(firstLeaf.getAttribute('aria-pressed')).toBe('true');
  expect(secondLeaf.classList.contains('dimmed')).toBe(true);

  firstLeaf.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  flushSync();
  expect(firstLeaf.getAttribute('aria-pressed')).toBe('false');
  expect(secondLeaf.classList.contains('dimmed')).toBe(false);
});

it('switches JustificationPanel between List and Flow views with TBox and ABox nodes', () => {
  const fact = (triple: WhyTriple, role: SupportFact['role']): SupportFact => ({
    triple: [triple.s, triple.p, triple.o],
    graph: 'default',
    role,
  });

  component = mount(JustificationPanel, {
    target,
    props: {
      ds: 'org',
      commit: 4,
      prefixes,
      classIri: `${EX}Cat`,
      initials: [
        {
          facts: [
            fact(t('Cat', SUB, 'Animal'), 'schema'),
            fact(t('tom', RDF_TYPE, 'Cat'), 'assertion'),
          ],
        },
      ],
      initialComplete: true,
    },
  });
  flushSync();

  expect(target.querySelector('[data-testid="justification-view-toggle"]')).not.toBeNull();
  expect(target.querySelector('[data-testid="proof-flow"]')).toBeNull();

  clickButton('Flow');
  const flow = target.querySelector('[data-testid="proof-flow"]')!;
  expect(flow).not.toBeNull();
  expect(flow.querySelectorAll('[data-node-kind="tbox"]')).toHaveLength(1);
  expect(flow.querySelectorAll('[data-node-kind="abox"]')).toHaveLength(1);
  expect(flow.querySelectorAll('[data-node-kind="finding"]')).toHaveLength(1);
  expect(text(flow.querySelector('[data-node-kind="finding"]'))).toContain('⊥ ex:Cat');

  chooseSyntax('Manchester');
  expect(text(flow.querySelector('[data-node-kind="tbox"] .node-label'))).toBe(
    'ex:Cat SubClassOf ex:Animal',
  );
  expect(text(flow.querySelector('[data-node-kind="abox"] .node-label'))).toBe(
    'ex:tom Type ex:Cat',
  );
});

it('copies properly escaped Mermaid flowchart TD output from the flow toolbar', async () => {
  const writeText = vi.fn(async () => {});
  vi.stubGlobal('navigator', { clipboard: { writeText } });

  const tree = sco('tom', 'Cat', 'Animal', leaf(t('tom', RDF_TYPE, 'Cat')));
  component = mount(ProofFlowDiagram, {
    target,
    props: { tree, syntax: 'manchester', prefixes },
  });
  flushSync();

  const copyBtn = target.querySelector<HTMLButtonElement>('[data-testid="copy-mermaid"]')!;
  copyBtn.click();
  await vi.waitFor(() => {
    expect(writeText).toHaveBeenCalledTimes(1);
  });
  const written = (writeText.mock.calls as unknown as [[string]])[0][0];
  expect(written.startsWith('flowchart TD\n')).toBe(true);
  expect(written).toContain(':::asserted');
  expect(written).toContain(':::rule');
  expect(written).toContain(':::conclusion');
  expect(written).toContain(' --> ');

  // Verify special-character escaping in pure flowToMermaid
  const evil = buildJustificationFlow(
    {
      facts: [
        {
          triple: [iri('a'), iri('label'), { type: 'literal', value: 'x "q" [b] (p) {c}; <t>' }],
          graph: 'default',
          role: 'assertion',
        },
      ],
      targetLabel: '✗ check at ex:a',
    },
    'raw',
    prefixes,
  );
  const mmd = flowToMermaid(evil);
  expect(mmd).toContain('&quot;');
  expect(mmd).toContain('#91;b#93;');
  expect(mmd).toContain('#40;p#41;');
  expect(mmd).toContain('#123;c#125;');
  expect(mmd).toContain('#59;');
  expect(mmd).toContain('&lt;t&gt;');

  // Verify DAG deduplication for shared premises and active path reachability
  const sharedLeaf = leaf(t('tom', RDF_TYPE, 'Cat'));
  const dagTree: Derivation = {
    id: 100,
    triple: t('tom', RDF_TYPE, 'Friend'),
    kind: 'derived',
    depth: 2,
    rule: { name: 'r', profile: 'custom' },
    premises: [
      sco('tom', 'Cat', 'Pet', sharedLeaf),
      sco('tom', 'Cat', 'Tame', { ...sharedLeaf, shared: true }),
    ],
  };
  const dag = buildDerivationFlow(dagTree, 'plain', prefixes);
  const sharedNodes = dag.nodes.filter((n) => n.label === 'tom is a Cat');
  expect(sharedNodes).toHaveLength(1);
  const path = computeActivePath(dag, sharedNodes[0].id);
  expect(path.nodes.size).toBeGreaterThanOrEqual(4);
});

it('preserves Flow view across Next derivations in WhyPanel', async () => {
  const t1 = chain();
  const t2 = sco('tom', 'Cat', 'Animal', leaf(t('tom', RDF_TYPE, 'Cat')));
  vi.stubGlobal(
    'fetch',
    vi.fn(async () =>
      Response.json({
        mode: 'why',
        entailed: true,
        commit: 4,
        source: 'demand',
        more: false,
        trees: [t1, t2],
      }),
    ),
  );

  component = mount(WhyPanel, {
    target,
    props: { ds: 'org', triple: t('tom', RDF_TYPE, 'Animal'), prefixes },
  });
  await vi.waitFor(() => {
    flushSync();
    expect(target.querySelector('[data-testid="proof-view-toggle"]')).not.toBeNull();
  });

  clickButton('Flow');
  expect(target.querySelector('[data-testid="proof-flow"]')).not.toBeNull();
  clickButton('Next');
  expect(target.querySelector('[data-testid="proof-flow"]')).not.toBeNull();
});

it('renders compact SHACL/ShEx ValidationTraceStrip with focus, path, value, and constraint', () => {
  component = mount(ValidationTraceStrip, {
    target,
    props: {
      focus: iri('alice'),
      path: iri('age'),
      value: { type: 'literal', value: 'bad' },
      constraint: 'sh:datatype',
      severity: 'violation',
      prefixes,
    },
  });
  flushSync();

  const strip = target.querySelector('[data-testid="validation-trace-strip"]')!;
  expect(strip).not.toBeNull();
  expect(text(strip)).toBe('ex:alice → ex:age → bad ✗ sh:datatype');
});

it('renders missing-value placeholder on ValidationTraceStrip when value is absent', () => {
  component = mount(ValidationTraceStrip, {
    target,
    props: {
      focus: iri('bob'),
      path: iri('name'),
      value: null,
      constraint: 'sh:minCount',
      severity: 'warning',
      missingValue: true,
      prefixes,
    },
  });
  flushSync();

  const strip = target.querySelector('[data-testid="validation-trace-strip"]')!;
  expect(text(strip)).toBe('ex:bob → ex:name → (missing) ⚠ sh:minCount');
});

it('preserves single-hypothesis whyNot, inconsistency, incomplete search, and stale/partial metadata in Mermaid export', async () => {
  const missingFact = t('tom', RDF_TYPE, 'Cat');
  const missingLeaf = leaf(missingFact, { missing: true, graph: undefined });
  const hypothesisTree = sco('tom', 'Cat', 'Animal', missingLeaf);

  // Single-hypothesis whyNot via WhyNotPanel with inconsistency + incomplete search
  vi.stubGlobal(
    'fetch',
    vi.fn(async () =>
      Response.json({
        mode: 'whyNot',
        entailed: false,
        commit: 5,
        complete: false,
        rules: [],
        hypotheses: [
          {
            missing: [missingFact],
            placeholders: [],
            tree: hypothesisTree,
            inconsistent: true,
          },
        ],
      }),
    ),
  );

  component = mount(WhyNotPanel, {
    target,
    props: { ds: 'org', subject: iri('tom'), prefixes },
  });
  flushSync();

  const valInput = target.querySelector<HTMLInputElement>('input[aria-label="Why not value"]')!;
  valInput.value = 'ex:Animal';
  valInput.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
  target
    .querySelector('form')!
    .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));

  await vi.waitFor(() => {
    flushSync();
    expect(target.querySelector('[data-testid="proof-view-toggle"]')).not.toBeNull();
  });

  clickButton('Flow');
  const flowEl = target.querySelector('[data-testid="proof-flow"]')!;
  const mmd = flowEl.getAttribute('data-mermaid') ?? '';
  expect(mmd).toContain('subgraph H1["Hypothesis 1: 1 missing fact"]');
  expect(mmd).toContain('? Hypothetical:');
  expect(mmd).toContain(':::hypothetical');
  expect(mmd).not.toContain('✓');
  expect(mmd).toContain('Inconsistency warning');
  expect(mmd).toContain('Search incomplete');
  expect(flowEl.querySelector('[data-node-kind="hypothetical"]')).not.toBeNull();
  expect(flowEl.querySelector('[data-node-kind="conclusion"]')).toBeNull();

  // Stale & partial why explanation in Mermaid export
  const staleGraph = buildDerivationFlow(chain(), 'plain', prefixes, {
    stale: true,
    partial: true,
    partialReason: 'timeout',
    readAtHead: true,
  });
  const staleMmd = flowToMermaid(staleGraph);
  expect(staleMmd).toContain('Partial derivation: timeout');
  expect(staleMmd).toContain('Stale inferences');
  expect(staleMmd).toContain('History fallback');
  expect(staleMmd).toContain(':::warning');

  // Incomplete justification in Mermaid export
  const incompleteJust = buildJustificationFlow(
    {
      facts: [{ triple: [iri('a'), iri(RDF_TYPE), iri('A')], graph: 'default', role: 'assertion' }],
      targetLabel: '✗ cax-dw at ex:a',
      incomplete: true,
    },
    'plain',
    prefixes,
  );
  expect(flowToMermaid(incompleteJust)).toContain('Support search incomplete');
});

it('resolves cross-tree shared premises and labels unavailable shared IDs explicitly', () => {
  const sharedPremise = sco('tom', 'Cat', 'Pet', leaf(t('tom', RDF_TYPE, 'Cat')));
  const tree1: Derivation = {
    id: 1,
    triple: t('tom', RDF_TYPE, 'Animal'),
    kind: 'derived',
    depth: 2,
    rule: { name: 'cax-sco', profile: 'owl-rl' },
    premises: [leaf(t('Pet', SUB, 'Animal')), sharedPremise],
  };
  const sharedRef: Derivation = {
    id: sharedPremise.id,
    triple: sharedPremise.triple,
    kind: 'derived',
    depth: 0,
    shared: true,
    premises: [],
  };
  const tree2: Derivation = {
    id: 20,
    triple: t('tom', RDF_TYPE, 'Animal'),
    kind: 'derived',
    depth: 2,
    rule: { name: 'custom-alt', profile: 'custom' },
    premises: [leaf(t('Pet', 'alias', 'Animal')), sharedRef],
  };

  // With sharedTrees from the full answer, tree2 resolves the shared premise with its rule & leaves.
  const resolved = buildDerivationFlow(tree2, 'plain', prefixes, { sharedTrees: [tree1, tree2] });
  expect(resolved.nodes.some((n) => n.kind === 'shared')).toBe(false);
  expect(resolved.nodes.some((n) => n.kind === 'asserted' && n.label === 'tom is a Cat')).toBe(
    true,
  );

  // Without sharedTrees (referenced shared ID unavailable), emits explicit shared ref node, not ordinary derived.
  const unresolved = buildDerivationFlow(tree2, 'plain', prefixes);
  const sharedNode = unresolved.nodes.find((n) => n.kind === 'shared');
  expect(sharedNode).toBeDefined();
  expect(sharedNode?.badge).toBe('shared ref (*)');
  expect(sharedNode?.dashed).toBe(true);
  expect(unresolved.nodes.some((n) => n.kind === 'derived' && n.label === 'tom is a Pet')).toBe(
    false,
  );
  expect(flowToMermaid(unresolved)).toContain(':::shared');
});

it('bounds every wrapped SVG text line and long badge while keeping full text in title and aria-label', () => {
  const longIri = `<http://example.org/${'segment/'.repeat(12)}ResourceName>`;
  const wrapped = wrapLabel(`a ${longIri} tail`, 34, 3);
  expect(wrapped.length).toBeLessThanOrEqual(3);
  for (const line of wrapped) {
    expect(line.length).toBeLessThanOrEqual(34);
  }

  const longGraph = `http://example.org/${'very-long-graph-segment/'.repeat(5)}g`;
  const longLeaf = leaf(
    t(`http://example.org/${'long-subject/'.repeat(6)}alice`, RDF_TYPE, 'Cat'),
    { graph: longGraph },
  );
  const longTree = sco('tom', 'Cat', 'Animal', longLeaf);
  const graph = buildDerivationFlow(longTree, 'raw', prefixes);
  const layout = layoutFlowGraph(graph);
  for (const node of layout.nodes) {
    const maxChars = node.pill ? 28 : 34;
    expect(node.badgeText.length).toBeLessThanOrEqual(maxChars);
    for (const line of node.lines) {
      expect(line.length).toBeLessThanOrEqual(maxChars);
    }
  }

  component = mount(ProofFlowDiagram, {
    target,
    props: { tree: longTree, syntax: 'raw', prefixes },
  });
  flushSync();

  const assertedNode = [
    ...target.querySelectorAll<SVGGElement>('[data-node-kind="asserted"]'),
  ].find((el) => (el.getAttribute('aria-label') ?? '').includes('very-long-graph-segment'))!;
  expect(assertedNode).toBeDefined();
  const renderedBadge = text(assertedNode.querySelector('.node-badge'));
  expect(renderedBadge.length).toBeLessThanOrEqual(34);
  expect(renderedBadge.endsWith('…')).toBe(true);
  expect(assertedNode.querySelector('title')?.textContent).toContain(longGraph);
  expect(assertedNode.getAttribute('aria-label')).toContain('long-subject');
});

it('lays a short proof out for a narrow box without cutting its labels', () => {
  // Explore's side panel is 380 px wide and leaves about 330 for the picture
  const graph = buildDerivationFlow(chain(), 'plain', prefixes);
  const wide = layoutFlowGraph(graph);
  expect(wide.width).toBeGreaterThan(330);
  const narrow = fitFlowGraph(graph, 330);
  // at most a few percent of scaling, so the 11 px labels stay readable
  expect(330 / narrow.width).toBeGreaterThan(0.9);
  for (const node of narrow.nodes) {
    expect(node.x).toBeGreaterThanOrEqual(0);
    expect(node.x + node.width).toBeLessThanOrEqual(narrow.width);
    expect(node.lines.join(' ')).toBe(node.label);
    expect(node.badgeText).toBe(node.badge);
  }
  // a box with room, or one that is not measured yet, has the wide layout
  expect(fitFlowGraph(graph, wide.width)).toEqual(wide);
  expect(fitFlowGraph(graph, 0)).toEqual(wide);
});

it('breaks a long IRI over lines in the narrow layout', () => {
  const lines = wrapLabel('<http://example.org/people/alice>', 20, 5, true);
  expect(lines.join('')).toBe('<http://example.org/people/alice>');
  for (const line of lines) expect(line.length).toBeLessThanOrEqual(20);
});

it('ends a truncated uninterrupted narrow label with an ellipsis', () => {
  const lines = wrapLabel('a'.repeat(101), 20, 5, true);
  expect(lines).toHaveLength(5);
  for (const line of lines) expect(line.length).toBeLessThanOrEqual(20);
  expect(lines[4].endsWith('…')).toBe(true);
});

it('handles unavailable and rejected clipboard cleanly and cleans up timers on unmount', async () => {
  vi.useFakeTimers();
  try {
    // 1. Clipboard unavailable
    vi.stubGlobal('navigator', {});
    const tree = sco('tom', 'Cat', 'Animal', leaf(t('tom', RDF_TYPE, 'Cat')));
    component = mount(ProofFlowDiagram, {
      target,
      props: { tree, syntax: 'plain', prefixes },
    });
    flushSync();

    const btn = target.querySelector<HTMLButtonElement>('[data-testid="copy-mermaid"]')!;
    btn.click();
    await Promise.resolve();
    flushSync();

    expect(btn.getAttribute('data-copy-state')).toBe('failed');
    expect(text(btn)).toBe('Copy failed');
    expect(text(btn)).not.toContain('Copied');
    expect(text(target.querySelector('[data-testid="copy-status"]'))).toContain('Copy failed');

    await unmount(component);
    component = undefined;
    expect(vi.getTimerCount()).toBe(0);

    // 2. Clipboard writeText rejects
    const writeText = vi.fn(async () => {
      throw new Error('denied');
    });
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    component = mount(ProofFlowDiagram, {
      target,
      props: { tree, syntax: 'plain', prefixes },
    });
    flushSync();

    const btn2 = target.querySelector<HTMLButtonElement>('[data-testid="copy-mermaid"]')!;
    btn2.click();
    await vi.waitFor(() => {
      expect(writeText).toHaveBeenCalledTimes(1);
    });
    await Promise.resolve();
    flushSync();

    expect(btn2.getAttribute('data-copy-state')).toBe('failed');
    expect(text(btn2)).toBe('Copy failed');
    expect(text(target.querySelector('[data-testid="copy-status"]'))).toContain('Copy failed');

    await unmount(component);
    component = undefined;
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    vi.useRealTimers();
  }
});

it('exposes interactive SVG flow nodes without conflicting role="img" ancestor', () => {
  const tree = sco('tom', 'Cat', 'Animal', leaf(t('tom', RDF_TYPE, 'Cat')));
  component = mount(ProofFlowDiagram, {
    target,
    props: { tree, syntax: 'plain', prefixes },
  });
  flushSync();

  const flow = target.querySelector('[data-testid="proof-flow"]')!;
  expect(flow.querySelector('[role="img"] [role="button"]')).toBeNull();
  expect(flow.querySelector('svg[role="img"]')).toBeNull();

  const svg = flow.querySelector('svg.flow-svg')!;
  expect(svg.getAttribute('role')).toBe('group');
  expect(svg.getAttribute('aria-label')).toContain('Proof flow for');
  const descId = svg.getAttribute('aria-describedby');
  expect(descId).toBeTruthy();
  expect(svg.querySelector(`desc#${CSS.escape(descId!)}`)).not.toBeNull();

  const buttons = [...svg.querySelectorAll('[role="button"]')];
  expect(buttons.length).toBeGreaterThanOrEqual(4);
  for (const btn of buttons) {
    expect(btn.getAttribute('tabindex')).toBe('0');
    expect(btn.getAttribute('aria-pressed')).toBe('false');
    expect(btn.getAttribute('aria-label')).toBeTruthy();
  }
});

it('renders accurate SHACL/ShEx cardinality trace guidance without mislabeling maxCount as missing', () => {
  // SHACL case-insensitive MinCount / MaxCount helper
  expect(shaclTraceAbsence('MinCount')).toEqual({ value: null, missingValue: true });
  expect(shaclTraceAbsence('minCount')).toEqual({ value: null, missingValue: true });
  expect(shaclTraceAbsence('MinCountConstraintComponent')).toEqual({
    value: null,
    missingValue: true,
  });
  expect(shaclTraceAbsence('MaxCount')).toEqual({ value: '(too many)', missingValue: false });
  expect(shaclTraceAbsence('QualifiedMaxCount')).toEqual({
    value: '(too many)',
    missingValue: false,
  });
  expect(shaclTraceAbsence('Datatype')).toEqual({ value: null, missingValue: false });

  // ShEx results: excessive cardinality vs zero-count missing cardinality
  const report: ShexReport = {
    conforms: false,
    counts: { conformant: 0, nonconformant: 2 },
    millis: 3,
    warnings: [],
    results: [
      {
        node: iri('alice'),
        shape: iri('MaxOne'),
        status: 'nonconformant',
        reason: 'too many tags',
        appinfo: {
          failures: [
            {
              kind: 'cardinality',
              predicate: `${EX}tag`,
              inverse: false,
              min: 0,
              max: 1,
              count: 3,
            },
          ],
        },
      },
      {
        node: iri('bob'),
        shape: iri('NeedOne'),
        status: 'nonconformant',
        reason: 'missing tag',
        appinfo: {
          failures: [
            {
              kind: 'cardinality',
              predicate: `${EX}tag`,
              inverse: false,
              min: 1,
              max: 1,
              count: 0,
            },
          ],
        },
      },
    ],
  };

  component = mount(ShexResults, {
    target,
    props: { report, prefixes, explore: (u) => `/explore?iri=${encodeURIComponent(u)}` },
  });
  flushSync();

  const toggles = [...target.querySelectorAll<HTMLButtonElement>('button.toggle')];
  expect(toggles).toHaveLength(2);
  toggles[0].click();
  toggles[1].click();
  flushSync();

  const strips = [...target.querySelectorAll('[data-testid="validation-trace-strip"]')];
  expect(strips).toHaveLength(2);
  expect(text(strips[0])).toContain('(too many: 3/1)');
  expect(text(strips[0])).not.toContain('(missing)');
  expect(text(strips[1])).toContain('(missing)');
});

it('preserves stale freshness and incomplete justification metadata through DiagnosticsPanel and JustificationPanel Mermaid exports', async () => {
  const fact = (triple: WhyTriple, role: SupportFact['role']): SupportFact => ({
    triple: [triple.s, triple.p, triple.o],
    graph: 'default',
    role,
  });

  // 1. Direct JustificationPanel with stale + commitsSince + incomplete
  component = mount(JustificationPanel, {
    target,
    props: {
      ds: 'org',
      commit: 7,
      prefixes,
      classIri: `${EX}Cat`,
      stale: true,
      commitsSince: 3,
      initials: [
        {
          facts: [
            fact(t('Cat', SUB, 'Animal'), 'schema'),
            fact(t('tom', RDF_TYPE, 'Cat'), 'assertion'),
          ],
        },
      ],
      initialComplete: false,
    },
  });
  flushSync();

  clickButton('Flow');
  const directMmd =
    target.querySelector('[data-testid="proof-flow"]')?.getAttribute('data-mermaid') ?? '';
  expect(directMmd).toContain('Stale inferences #40;3 commits behind#41;');
  expect(directMmd).toContain('Support search incomplete');
  expect(directMmd).toContain(':::warning');

  await unmount(component);
  component = undefined;
  target.innerHTML = '';

  // 2. Full production DiagnosticsPanel -> JustificationPanel -> ProofFlowDiagram path
  vi.stubGlobal(
    'fetch',
    vi.fn(async () =>
      Response.json({
        diagnosticsFormat: 1,
        dataset: 'org',
        commit: 9,
        computedAt: '2026-01-01T00:00:00Z',
        scope: {
          graph: 'default',
          inferences: {
            included: true,
            profile: 'owl-rl',
            stale: true,
            commitsSince: 2,
          },
          closure: 'subclass',
        },
        status: 'incomplete',
        note: 'Checked against materialized inferences.',
        checks: [
          {
            id: 'disjoint-classes',
            rules: ['cax-dw'],
            severity: 'inconsistency',
            status: 'truncated',
            findings: 1,
            millis: 2,
          },
        ],
        findings: [
          {
            check: 'disjoint-classes',
            rule: 'cax-dw',
            severity: 'inconsistency',
            focus: iri('tom'),
            evidence: { classes: [iri('Cat'), iri('Dog')] },
            basis: 'uses-inferences',
            message: 'ex:tom is both ex:Cat and ex:Dog',
            justification: {
              facts: [
                fact(t('Cat', SUB, 'Animal'), 'schema'),
                fact(t('tom', RDF_TYPE, 'Cat'), 'assertion'),
              ],
            },
            justificationComplete: false,
          },
        ],
        justificationsComplete: false,
        justificationChecks: 1,
      }),
    ),
  );

  component = mount(DiagnosticsPanel, {
    target,
    props: {
      name: 'org',
      hasInferences: true,
      stale: true,
      prefixes,
      explore: (u: string) => `/explore?iri=${encodeURIComponent(u)}`,
    },
  });
  flushSync();

  clickButton('Run checks');
  await vi.waitFor(() => {
    flushSync();
    expect(target.querySelector('tbody details')).not.toBeNull();
  });

  const details = target.querySelector<HTMLDetailsElement>('tbody details')!;
  details.open = true;
  flushSync();

  clickButton('Flow');
  const panelMmd =
    target.querySelector('[data-testid="proof-flow"]')?.getAttribute('data-mermaid') ?? '';
  expect(panelMmd).toContain('Stale inferences #40;2 commits behind#41;');
  expect(panelMmd).toContain('Support search incomplete');
  expect(panelMmd).toContain(':::tbox');
  expect(panelMmd).toContain(':::abox');
});

it('renders overlayTraceGuidance consistently for SHACL HasValue/Qualified counts and ShEx positive under-min counts', () => {
  const SH = WELL_KNOWN.sh;
  const hasVal = fromShacl({
    focusNode: iri('alice'),
    resultPath: iri('role'),
    value: null,
    sourceShape: iri('AdminShape'),
    sourceConstraintComponent: { type: 'uri', value: `${SH}HasValueConstraintComponent` },
    severity: { type: 'uri', value: `${SH}Violation` },
    messages: [],
  });
  const qMax = fromShacl({
    focusNode: iri('alice'),
    resultPath: iri('tag'),
    value: null,
    sourceShape: iri('TagShape'),
    sourceConstraintComponent: {
      type: 'uri',
      value: `${SH}QualifiedMaxCountConstraintComponent`,
    },
    severity: { type: 'uri', value: `${SH}Violation` },
    messages: [],
  });
  const [underMin] = fromShex({
    node: iri('bob'),
    shape: iri('NeedTwo'),
    status: 'nonconformant',
    appinfo: {
      failures: [
        {
          kind: 'cardinality',
          predicate: `${EX}tag`,
          inverse: false,
          min: 2,
          max: 4,
          count: 1,
        },
      ],
    },
  });

  const gHasVal = overlayTraceGuidance(hasVal);
  const gQMax = overlayTraceGuidance(qMax);
  const gUnderMin = overlayTraceGuidance(underMin);

  expect(gHasVal.missingValue).toBe(true);
  expect(gQMax.value).toBe('(too many)');
  expect(gUnderMin).toEqual({
    summary: '(too few: 1/2)',
    value: '(too few: 1/2)',
    missingValue: false,
  });

  component = mount(ValidationTraceStrip, {
    target,
    props: {
      focus: underMin.focus,
      path: underMin.path,
      value: gUnderMin.value,
      constraint: underMin.kind,
      severity: underMin.severity,
      missingValue: gUnderMin.missingValue,
      prefixes,
    },
  });
  flushSync();

  const stripText = text(target.querySelector('[data-testid="validation-trace-strip"]'));
  expect(stripText).toContain('(too few: 1/2)');
  expect(stripText).not.toContain('(missing)');
  expect(stripText).not.toContain('no value');
});

it('invalidates pending clipboard writes on unmount, graph replacement, and newer copy attempts', async () => {
  vi.useFakeTimers();
  try {
    const deferred = () => {
      let resolve!: () => void;
      let reject!: (err: unknown) => void;
      const promise = new Promise<void>((res, rej) => {
        resolve = res;
        reject = rej;
      });
      return { promise, resolve, reject };
    };
    const flushMicrotasks = async () => {
      await Promise.resolve();
      await Promise.resolve();
      flushSync();
    };

    const tree1 = sco('tom', 'Cat', 'Animal', leaf(t('tom', RDF_TYPE, 'Cat')));
    const tree2 = sco('rex', 'Dog', 'Animal', leaf(t('rex', RDF_TYPE, 'Dog')));

    // 1. Deferred resolution after unmount must not schedule a timer.
    const d1 = deferred();
    vi.stubGlobal('navigator', { clipboard: { writeText: vi.fn(() => d1.promise) } });
    component = mount(ProofFlowDiagram, {
      target,
      props: { tree: tree1, syntax: 'plain', prefixes },
    });
    flushSync();
    target.querySelector<HTMLButtonElement>('[data-testid="copy-mermaid"]')!.click();
    await unmount(component);
    component = undefined;
    d1.resolve();
    await flushMicrotasks();
    expect(vi.getTimerCount()).toBe(0);

    // 2. Deferred rejection after unmount must not schedule a timer.
    const d2 = deferred();
    vi.stubGlobal('navigator', { clipboard: { writeText: vi.fn(() => d2.promise) } });
    component = mount(ProofFlowDiagram, {
      target,
      props: { tree: tree1, syntax: 'plain', prefixes },
    });
    flushSync();
    target.querySelector<HTMLButtonElement>('[data-testid="copy-mermaid"]')!.click();
    await unmount(component);
    component = undefined;
    d2.reject(new Error('denied after unmount'));
    await flushMicrotasks();
    expect(vi.getTimerCount()).toBe(0);

    // 3. Deferred resolution after graph replacement must bail without updating state or scheduling timers.
    const d3 = deferred();
    vi.stubGlobal('navigator', { clipboard: { writeText: vi.fn(() => d3.promise) } });
    const reactiveProps1 = $state({ tree: tree1, syntax: 'plain' as const, prefixes });
    component = mount(ProofFlowDiagram, { target, props: reactiveProps1 });
    flushSync();
    const btn3 = target.querySelector<HTMLButtonElement>('[data-testid="copy-mermaid"]')!;
    btn3.click();
    reactiveProps1.tree = tree2;
    flushSync();
    d3.resolve();
    await flushMicrotasks();
    expect(btn3.getAttribute('data-copy-state')).toBe('idle');
    expect(text(target.querySelector('[data-testid="copy-status"]'))).toBe('');
    expect(vi.getTimerCount()).toBe(0);
    await unmount(component);
    component = undefined;

    // 4. Deferred rejection after graph replacement must bail without updating state or scheduling timers.
    const d4 = deferred();
    vi.stubGlobal('navigator', { clipboard: { writeText: vi.fn(() => d4.promise) } });
    const reactiveProps2 = $state({ tree: tree1, syntax: 'plain' as const, prefixes });
    component = mount(ProofFlowDiagram, { target, props: reactiveProps2 });
    flushSync();
    const btn4 = target.querySelector<HTMLButtonElement>('[data-testid="copy-mermaid"]')!;
    btn4.click();
    reactiveProps2.tree = tree2;
    flushSync();
    d4.reject(new Error('denied after graph swap'));
    await flushMicrotasks();
    expect(btn4.getAttribute('data-copy-state')).toBe('idle');
    expect(text(target.querySelector('[data-testid="copy-status"]'))).toBe('');
    expect(vi.getTimerCount()).toBe(0);
    await unmount(component);
    component = undefined;

    // 5. Superseded copy attempt: older deferred rejection must not clobber newer success.
    const first = deferred();
    const second = deferred();
    const writeText = vi
      .fn<() => Promise<void>>()
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    component = mount(ProofFlowDiagram, {
      target,
      props: { tree: tree1, syntax: 'plain', prefixes },
    });
    flushSync();
    const btn5 = target.querySelector<HTMLButtonElement>('[data-testid="copy-mermaid"]')!;
    btn5.click();
    btn5.click();
    second.resolve();
    await flushMicrotasks();
    expect(btn5.getAttribute('data-copy-state')).toBe('copied');
    first.reject(new Error('stale failure'));
    await flushMicrotasks();
    expect(btn5.getAttribute('data-copy-state')).toBe('copied');
    expect(text(target.querySelector('[data-testid="copy-status"]'))).toContain('Copied');
  } finally {
    vi.useRealTimers();
  }
});
