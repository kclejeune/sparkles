import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { SupportFact, Term } from './api';
import JustificationPanel from './components/JustificationPanel.svelte';
import ProofTree from './components/ProofTree.svelte';
import WhyPanel from './components/WhyPanel.svelte';
import { iriForm } from './iri-form.svelte';
import { manchesterParts, namer, plainParts, proofSummary, type Part } from './proof-text';
import { RDF_TYPE, WELL_KNOWN } from './rdf';
import type { Derivation, WhyTriple } from './why';

const EX = 'http://example.org/';
const prefixes = { ex: EX, other: 'http://other.test/' };
const SUB = WELL_KNOWN.rdfs + 'subClassOf';
const iri = (v: string): Term => ({ type: 'uri', value: v.includes(':') ? v : EX + v });
const t = (s: string, p: string, o: string): WhyTriple => ({ s: iri(s), p: iri(p), o: iri(o) });
let id = 0;
const leaf = (triple: WhyTriple, over: Partial<Derivation> = {}): Derivation => ({
  id: ++id,
  triple,
  kind: 'asserted',
  depth: 0,
  graph: 'default',
  ...over,
});
const sco = (who: string, from: string, to: string, premise: Derivation): Derivation => ({
  id: ++id,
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
function show(tree: Derivation, props: Record<string, unknown> = {}) {
  component = mount(ProofTree, { target, props: { tree, prefixes, ...props } });
  flushSync();
}
beforeEach(() => {
  id = 0;
  iriForm.setRaw(false);
});
afterEach(async () => {
  if (component) await unmount(component);
  component = undefined;
  iriForm.setRaw(false);
  target.innerHTML = '';
});

const text = (el: Element | null | undefined) => el?.textContent?.replace(/\s+/g, ' ').trim() ?? '';
const facts = () => [...target.querySelectorAll('[data-syntax]')].map(text);
const hows = () => [...target.querySelectorAll('.how')].map(text);
const written = (parts: Part[]) => parts.map((p) => (typeof p === 'string' ? p : p.text)).join('');
function choose(label: string) {
  const option = [...target.querySelectorAll('label')].find((l) => text(l) === label)!;
  option.querySelector('input')!.click();
  flushSync();
}

it('says the whole chain in one line above the causes', () => {
  show(chain());
  expect(text(target.querySelector('[data-testid="proof-summary"]'))).toBe(
    'tom is an Animal because every Mammal is an Animal, every Cat is a Mammal and tom is a Cat.',
  );
  expect(facts()).toEqual([
    'every Mammal is an Animal',
    'tom is a Mammal',
    'every Cat is a Mammal',
    'tom is a Cat',
  ]);
  expect(hows()).toEqual([
    'derived by cax-sco (subclass)',
    'asserted · graph ex:ontology',
    'derived by cax-sco (subclass)',
    'asserted · graph ex:ontology',
    'asserted · graph default',
  ]);
  expect(target.querySelector('.rule')?.getAttribute('title')).toBe('Rule of the owl-rl profile');
});

it('switches every fact between words, Manchester syntax and raw RDF', () => {
  show(chain(), { root: true });
  const group = target.querySelector('[role="radiogroup"]')!;
  expect([...group.querySelectorAll('input')].map((i) => i.checked)).toEqual([true, false, false]);
  expect(new Set([...group.querySelectorAll('input')].map((i) => i.name)).size).toBe(1);
  choose('Manchester');
  expect(facts().slice(0, 2)).toEqual(['ex:tom Type ex:Animal', 'ex:Mammal SubClassOf ex:Animal']);
  choose('Raw RDF');
  expect(facts()[0]).toBe(`<${EX}tom> <${RDF_TYPE}> <${EX}Animal>`);
  choose('Plain');
  expect(facts()[0]).toBe('tom is an Animal');
});

it('starts in raw RDF when the page shows raw RDF', () => {
  iriForm.setRaw(true);
  show(chain());
  expect(facts()[1]).toBe(`<${EX}tom> <${RDF_TYPE}> <${EX}Mammal>`);
});

it('opens an asserted leaf to its statement, and an entity to its page', () => {
  const onopen = vi.fn();
  show(chain(), { onopen });
  const leaves = [...target.querySelectorAll<HTMLButtonElement>('button.leaf')];
  expect(leaves).toHaveLength(3);
  expect(target.querySelector('pre')).toBeNull();
  leaves[0].click();
  flushSync();
  expect(leaves[0].getAttribute('aria-expanded')).toBe('true');
  expect(target.querySelector('pre')?.textContent).toBe(
    `GRAPH <${EX}ontology> {\n  <${EX}Mammal> <${SUB}> <${EX}Animal> .\n}`,
  );
  leaves[0].click();
  flushSync();
  expect(target.querySelector('pre')).toBeNull();
  target.querySelector<HTMLButtonElement>('[data-syntax] button')!.click();
  expect(onopen).toHaveBeenCalledWith(`${EX}Mammal`);
});

it('folds the premises of a derived fact', () => {
  show(chain());
  const folds = target.querySelectorAll<HTMLButtonElement>('button.fold');
  expect(folds).toHaveLength(2);
  folds[1].click();
  flushSync();
  expect(folds[1].getAttribute('aria-expanded')).toBe('false');
  expect(facts()).toEqual(['every Mammal is an Animal', 'tom is a Mammal']);
});

it('marks shared, cut, axiomatic and missing facts', () => {
  const onexpand = vi.fn();
  const cut = leaf(t('tom', RDF_TYPE, 'Pet'), { kind: 'ref', graph: undefined, depth: 3 });
  const tree: Derivation = {
    ...sco('tom', 'Cat', 'Friend', cut),
    premises: [
      cut,
      leaf(t('tom', RDF_TYPE, 'Cat'), {
        kind: 'derived',
        shared: true,
        graph: undefined,
        rule: { name: 'rdfs9', profile: 'rdfs' },
      }),
      leaf(t('Cat', SUB, 'Cat'), {
        kind: 'axiom',
        graph: undefined,
        rule: { name: 'rule@line 13', profile: 'rdfs' },
      }),
      leaf(t('tom', 'likes', 'fish'), { missing: true }),
      leaf(t('tom', 'likes', 'milk'), { graph: undefined }),
      leaf(t('tom', 'likes', 'rain'), { kind: 'unexplained', graph: undefined }),
    ],
  };
  show(tree, { onexpand, missing: 'added by this write' });
  expect(hows().slice(1)).toEqual([
    'derived deeper than shown',
    'derived by rdfs9 (subclass) · as above',
    'axiom of rule@line 13',
    'added by this write',
    'asserted · RDFS schema',
    'not explained within the search budget',
  ]);
  const expand = [...target.querySelectorAll('button')].find((b) => text(b) === 'Expand')!;
  expand.click();
  expect(onexpand).toHaveBeenCalledWith(cut);
  // a hypothesis is not stated as the reason of a fact
  expect(text(target.querySelector('[data-testid="proof-summary"]'))).toBe(
    'If tom is a Pet, tom likes fish, tom likes milk and 1 more fact, then tom is a Friend.',
  );
});

it('names a rule program relation and an asserted root', () => {
  const rel = 'urn:x-sparkles:rel:near';
  const atom = leaf(t(rel, rel, rel), {
    kind: 'unexplained',
    graph: undefined,
    relation: { name: 'near', args: [iri('a'), iri('b')] },
  });
  const tree = { ...sco('a', 'X', 'Y', atom), premises: [atom] };
  show(tree);
  expect(text(target.querySelector('[data-relation="near"]'))).toBe('near(ex:a, ex:b)');
  const name = namer([], prefixes);
  expect(proofSummary(tree, name, prefixes)).toBe('a is a Y because near(a, b).');
  expect(proofSummary(leaf(t('a', 'likes', 'b')), name, prefixes)).toBe(
    'a likes b, which is stated in the data.',
  );
});

it('writes OWL axioms in words and in Manchester syntax', () => {
  const owl = (n: string) => WELL_KNOWN.owl + n;
  const rows: [WhyTriple, string, string][] = [
    [
      t('partOf', RDF_TYPE, owl('TransitiveProperty')),
      'partOf is transitive',
      'Transitive: ex:partOf',
    ],
    [t('has', owl('inverseOf'), 'of'), 'has is the inverse of of', 'ex:has InverseOf ex:of'],
    [t('A', owl('disjointWith'), 'B'), 'nothing is in both A and B', 'ex:A DisjointWith ex:B'],
    [
      t('p', WELL_KNOWN.rdfs + 'domain', 'C'),
      'whatever has the property p is a C',
      'ex:p Domain ex:C',
    ],
    [t('a', 'worksFor', 'b'), 'a works for b', 'ex:a ex:worksFor ex:b'],
    [
      { ...t('A', SUB, 'B'), o: { type: 'bnode', value: 'r' } },
      'every A is in the class _:r',
      'ex:A SubClassOf _:r',
    ],
  ];
  for (const [triple, plain, manchester] of rows) {
    const name = namer([triple], prefixes);
    expect(written(plainParts(triple, name, prefixes))).toBe(plain);
    expect(written(manchesterParts(triple, prefixes))).toBe(manchester);
  }
  const age: WhyTriple = {
    ...t('a', 'age', 'b'),
    o: { type: 'literal', value: '7', datatype: WELL_KNOWN.xsd + 'integer' },
  };
  expect(written(manchesterParts(age, prefixes))).toBe('ex:a ex:age "7"^^xsd:integer');
});

it.each(['constructor', 'toString', '__proto__'])(
  'writes a type named owl:%s as an ordinary class',
  (local) => {
    const triple = t('x', RDF_TYPE, WELL_KNOWN.owl + local);
    const names = { ...prefixes, owl: WELL_KNOWN.owl };
    const plain = written(plainParts(triple, namer([triple], names), names));
    expect(plain).toMatch(new RegExp(`^x is an? ${local}$`));
    expect(written(manchesterParts(triple, names))).toBe(`ex:x Type owl:${local}`);
  },
);

it('keeps two entities with one local name apart', () => {
  show(
    sco('tom', 'http://other.test/Cat', 'Cat', leaf(t('tom', RDF_TYPE, 'http://other.test/Cat'))),
  );
  expect(facts()).toEqual(['every other:Cat is an ex:Cat', 'tom is an other:Cat']);
});

it('summarizes a justification and switches the syntax of its facts', () => {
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
  const section = target.querySelector('section[aria-label="Justification 1"]')!;
  expect(text(section)).toContain(
    'It follows from 1 schema axiom and 1 data assertion together, and each one is needed.',
  );
  expect(facts()).toEqual(['every Cat is an Animal', 'tom is a Cat']);
  choose('Manchester');
  expect(facts()).toEqual(['ex:Cat SubClassOf ex:Animal', 'ex:tom Type ex:Cat']);
});

it('follows the Raw RDF switch of the page until a syntax is chosen here', () => {
  show(chain(), { root: true });
  iriForm.setRaw(true);
  flushSync();
  expect(facts()[0]).toBe(`<${EX}tom> <${RDF_TYPE}> <${EX}Animal>`);
  iriForm.setRaw(false);
  flushSync();
  expect(facts()[0]).toBe('tom is an Animal');
  choose('Manchester');
  iriForm.setRaw(true);
  flushSync();
  expect(facts()[0]).toBe('ex:tom Type ex:Animal');
});

it('keeps the chosen plain syntax for literals and triple terms on a raw RDF page', () => {
  const age: Term = { type: 'literal', value: '12345', datatype: WELL_KNOWN.xsd + 'integer' };
  const claim: Term = {
    type: 'triple',
    value: { subject: iri('tom'), predicate: iri('age'), object: age },
  };
  const tree = {
    ...sco('tom', 'Cat', 'Pet', leaf(t('tom', RDF_TYPE, 'Cat'))),
    premises: [
      leaf({ ...t('tom', 'age', 'x'), o: age }),
      leaf({ ...t('ann', 'says', 'x'), o: claim }),
    ],
  };
  iriForm.setRaw(true);
  show(tree);
  expect(facts()[0]).toContain('"12345"^^<');
  choose('Plain');
  expect(facts()).toEqual(['tom age 12,345', 'ann says «ex:tom ex:age 12,345»']);
  choose('Raw RDF');
  expect(facts()[0]).toContain('"12345"^^<');
});

it('is a native nested list', () => {
  show(chain());
  expect(target.querySelectorAll('[role="tree"], [role="group"], [role="treeitem"]')).toHaveLength(
    0,
  );
  const list = target.querySelector('ul[aria-label="Derivation"]')!;
  expect(list.querySelectorAll(':scope > li > ul > li')).toHaveLength(2);
});

it('writes the conclusion of the Why panel in the syntax of its proof', async () => {
  const answer = { mode: 'why', entailed: true, commit: 4, source: 'demand', more: false };
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => Response.json({ ...answer, trees: [chain()] })),
  );
  try {
    const triple = t('tom', RDF_TYPE, 'Animal');
    component = mount(WhyPanel, { target, props: { ds: 'org', triple, prefixes } });
    await vi.waitFor(() => {
      flushSync();
      expect(target.querySelector('[data-testid="proof-summary"]')).not.toBeNull();
    });
    const conclusion = () => text(target.querySelector('.target [data-syntax]'));
    expect(conclusion()).toBe('tom is an Animal');
    choose('Manchester');
    expect(conclusion()).toBe('ex:tom Type ex:Animal');
    expect(facts()[1]).toBe('ex:Mammal SubClassOf ex:Animal');
    choose('Raw RDF');
    expect(conclusion()).toBe(`<${EX}tom> <${RDF_TYPE}> <${EX}Animal>`);
  } finally {
    vi.unstubAllGlobals();
  }
});
