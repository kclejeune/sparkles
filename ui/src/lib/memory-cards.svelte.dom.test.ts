import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { RecallResult } from './ask-api';
import RecallView from './components/RecallView.svelte';
import { iriForm } from './iri-form.svelte';
import { factRdf, interval, predicateWords } from './memory';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

const target = document.body;
let component: object | undefined;
const prefixes = {
  ex: 'http://example.org/',
  xsd: 'http://www.w3.org/2001/XMLSchema#',
};
const result: RecallResult = {
  dataset: 'org',
  commit: 7,
  prefixes,
  truncated: false,
  entities: [
    {
      iri: 'ex:ana',
      label: 'Ana Lima',
      types: ['ex:Person'],
      hop: 0,
      facts: [
        { s: 'ex:ana', p: 'ex:memberOf', o: 'ex:payments', citation: 1, status: 'unreviewed' },
        { s: 'ex:ana', p: 'ex:startDate', o: '"2025-11-14"^^xsd:date', citation: 2 },
        { s: 'ex:ana', p: 'ex:startDate', o: '"2025-11-17"^^xsd:date', citation: 3 },
      ],
    },
    { iri: 'ex:payments', label: 'Payments team', types: [], hop: 1, facts: [] },
  ],
  citations: [
    {
      id: 1,
      graph: 'https://example.org/notes',
      reifier: '<urn:uuid:r1>',
      source: 'https://example.org/notes/8',
      at: '2026-10-08T09:14:00Z',
      by: '<urn:x-sparkles:principal:agent-7>',
      confidence: 0.9,
      validFrom: '2026-10-06T00:00:00Z',
      quote: 'Ana moved to "payments".',
      status: 'unreviewed',
    },
    { id: 2, graph: 'urn:hr' },
    { id: 3, graph: 'urn:notes', reifier: 'urn:r3' },
  ],
  conflicts: [
    {
      s: 'ex:ana',
      p: 'ex:startDate',
      values: [
        { o: '"2025-11-14"^^xsd:date', citation: 2 },
        { o: '"2025-11-17"^^xsd:date', citation: 3 },
      ],
    },
  ],
};
const old = {
  s: 'ex:ana',
  p: 'ex:memberOf',
  o: 'ex:platform',
  graph: 'urn:notes',
  reifier: '<urn:uuid:r0>',
  at: '2026-10-01T10:02:11Z',
  invalidatedAt: '2026-10-08T09:14:00Z',
  replacedBy: '<urn:uuid:r1>',
};

function show(entities = [result.entities[0]]) {
  component = mount(RecallView, {
    target,
    props: { result, prefixes, entities, superseded: [old] },
  });
  flushSync();
}
const card = (p: string) => target.querySelector<HTMLElement>(`article[aria-label="${p}"]`)!;
const badges = (el: Element) =>
  [...el.querySelectorAll('.badge')].map((b) => b.textContent?.trim());

beforeEach(() => iriForm.update('label', ['en']));
afterEach(async () => {
  iriForm.setRaw(false);
  if (component) await unmount(component);
  component = undefined;
  target.replaceChildren();
});

it('reads a remembered fact as a sentence with its state, confidence and source', () => {
  show();
  const member = card('ex:memberOf');
  expect(target.querySelector('.ehead')?.textContent).toContain('Ana Lima');
  expect(member.querySelector('.pred')?.textContent?.trim()).toBe('member of');
  expect(member.querySelector('.vo')?.textContent?.trim()).toBe('Payments team');
  expect(badges(member)).toEqual(['active', 'unreviewed', 'confidence 0.90', 'superseded']);
  expect(member.querySelector('time')?.textContent).toBe('Oct 8, 2026, 09:14 UTC');
  expect(member.textContent).toContain('agent-7');
});

it('marks both values of a disagreement as disputed and leaves out unknown confidence', () => {
  show();
  const start = card('ex:startDate');
  expect(badges(start)).toEqual(['disputed', 'disputed']);
  expect(start.querySelector('.vo')?.textContent?.trim()).toBe('Nov 14, 2025');
});

it('keeps reifiers out of the page until the provenance is opened', () => {
  show();
  expect(target.textContent).not.toContain('rdf:reifies');
  expect(target.textContent).not.toContain('prov:');
  const details = card('ex:memberOf').querySelector('details')!;
  expect(details.open).toBe(false);
  expect(details.querySelector('summary')?.textContent).toBe('Inspect RDF & provenance');
  details.open = true;
  details.dispatchEvent(new Event('toggle'));
  flushSync();
  const rdf = details.querySelector('pre')!.textContent!;
  expect(rdf).toContain('<urn:uuid:r1> rdf:reifies <<( ex:ana ex:memberOf ex:payments )>>');
  expect(rdf).toContain('prov:wasDerivedFrom <https://example.org/notes/8>');
  expect(details.textContent).toContain('Oct 6, 2026, 00:00 UTC → open');
  expect(details.textContent).toContain('Oct 8, 2026, 09:14 UTC → open');
  details.open = false;
  details.dispatchEvent(new Event('toggle'));
  flushSync();
  expect(target.textContent).not.toContain('rdf:reifies');
});

it('shows predicates and values in RDF syntax when Raw RDF is on', () => {
  show();
  iriForm.setRaw(true);
  flushSync();
  const member = card('ex:memberOf');
  expect(member.querySelector('.pred')?.textContent?.trim()).toBe('<http://example.org/memberOf>');
  expect(member.querySelector('.vo')?.textContent?.trim()).toBe('<http://example.org/payments>');
});

it('writes the reifier, its interval in the store and its replacement as Turtle', () => {
  expect(factRdf(old, old, prefixes)).toBe(
    `PREFIX ex: <http://example.org/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>

<urn:uuid:r0> rdf:reifies <<( ex:ana ex:memberOf ex:platform )>> ;
  prov:generatedAtTime "2026-10-01T10:02:11Z"^^xsd:dateTime ;
  prov:invalidatedAtTime "2026-10-08T09:14:00Z"^^xsd:dateTime .
<urn:uuid:r1> prov:wasRevisionOf <urn:uuid:r0> .`,
  );
  const [cited] = result.citations;
  expect(factRdf(result.entities[0].facts[0], cited, prefixes)).toContain(
    'spk:quote "Ana moved to \\"payments\\"." .',
  );
  // a bare IRI is written as one, and a fact without a reifier is only its triple
  expect(factRdf(result.entities[0].facts[2], result.citations[2], prefixes)).toContain(
    '<urn:r3> rdf:reifies',
  );
  expect(factRdf(result.entities[0].facts[1], result.citations[1], prefixes)).toMatch(
    /ex:ana ex:startDate "2025-11-14"\^\^xsd:date \.$/,
  );
});

it('names predicates and intervals in words', () => {
  expect(predicateWords('<http://x/hasFull_name>', {})).toBe('has full name');
  expect(predicateWords('<http://www.wikidata.org/prop/P31>', {})).toBe('P31');
  expect(interval(undefined, undefined)).toBe('not recorded');
  expect(interval('2026-01-01', undefined)).toBe('Jan 1, 2026 → open');
  expect(interval(undefined, '2026')).toBe('unknown start → 2026');
});
