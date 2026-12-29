import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { SupportFact, Term } from './api';
import JustificationPanel from './components/JustificationPanel.svelte';
import ProofFlowDiagram from './components/ProofFlowDiagram.svelte';
import ProofTree from './components/ProofTree.svelte';
import ValidationTraceStrip from './components/ValidationTraceStrip.svelte';
import WhyNotPanel from './components/WhyNotPanel.svelte';
import WhyPanel from './components/WhyPanel.svelte';
import { iriForm } from './iri-form.svelte';
import {
  buildDerivationFlow,
  buildJustificationFlow,
  computeActivePath,
  flowToMermaid,
} from './proof-flow';
import { RDF_TYPE, WELL_KNOWN } from './rdf';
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
  const svg = flow.querySelector('svg[role="img"]')!;
  expect(svg).not.toBeNull();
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
