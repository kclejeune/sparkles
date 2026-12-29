import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { RecallResult } from './ask-api';
import ox from 'oxigraph';
import { quotation } from './compact';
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
      quote: '"Ana moved to \\"payments\\"."',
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

function show(entities = [result.entities[0]], from = result) {
  component = mount(RecallView, {
    target,
    props: { result: from, prefixes, entities, superseded: [old] },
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

/** The copied RDF of a disclosure, which has to parse. */
function rdfOf(details: HTMLDetailsElement): string {
  details.open = true;
  details.dispatchEvent(new Event('toggle'));
  flushSync();
  const rdf = details.querySelector('pre')!.textContent!;
  new ox.Store().load(rdf, { format: 'text/turtle' });
  return rdf;
}

it('shows and copies incoming facts with the subject that each one has', () => {
  const entity = {
    ...result.entities[0],
    facts: [
      { s: 'ex:ana', p: 'ex:manages', o: 'ex:kai', citation: 2 },
      { s: 'ex:bo', p: 'ex:manages', o: 'ex:ana', citation: 1 },
      { s: 'ex:payments', p: 'ex:manages', o: 'ex:ana', citation: 3 },
    ],
  };
  show([entity]);
  expect(card('ex:manages').querySelector('.vo')?.textContent?.trim()).toBe('ex:kai');
  const incoming = card('ex:manages (incoming)');
  expect(incoming.querySelector('.pred')?.textContent).toContain('incoming');
  const values = [...incoming.querySelectorAll('.vo')].map((v) =>
    v.textContent?.replace(/\s+/g, ' ').trim(),
  );
  expect(values).toEqual(['ex:bo → Ana Lima', 'Payments team → Ana Lima']);
  const [bo, payments] = [...incoming.querySelectorAll('details')].map(rdfOf);
  expect(bo).toContain('rdf:reifies <<( ex:bo ex:manages ex:ana )>>');
  expect(payments).toContain('<urn:r3> rdf:reifies <<( ex:payments ex:manages ex:ana )>>');
});

it('marks an incoming fact as disputed by the conflicts of its own subject', () => {
  const from: RecallResult = {
    ...result,
    conflicts: [
      {
        s: 'ex:bo',
        p: 'ex:manages',
        values: [
          { o: 'ex:ana', citation: 1 },
          { o: 'ex:kai', citation: 3 },
        ],
      },
    ],
  };
  const facts = ['ex:bo', 'ex:cy'].map((s) => ({ s, p: 'ex:manages', o: 'ex:ana', citation: 1 }));
  show([{ ...result.entities[0], facts }], from);
  const badges = [...card('ex:manages (incoming)').querySelectorAll('.chips')];
  expect(badges.map((b) => b.textContent?.trim())).toEqual(['disputed', 'active']);
});

it('reads the quotation of a citation out of its compact literal', () => {
  expect(quotation('"a \\"b\\"\\n\\u0007c"')).toEqual({ text: 'a "b"\n\u0007c', cut: false });
  expect(quotation('"Lorem"…(+12 chars)')).toEqual({ text: 'Lorem…', cut: true });
  expect(quotation(`"${'x'.repeat(300)}…"`).cut).toBe(true);
  expect(quotation('"It goes on…"')).toEqual({ text: 'It goes on…', cut: false });
  show();
  expect(card('ex:memberOf').querySelector('.quote')?.textContent).toBe('Ana moved to "payments".');
});

it('offers no RDF for a fact whose term recall shortened', () => {
  const fact = { s: 'ex:ana', p: 'ex:bio', o: '"Lorem"@en…(+4519 chars)' };
  const cite = { id: 9, graph: 'g', reifier: 'urn:r9' };
  expect(factRdf(fact, cite, prefixes)).toBeNull();
  expect(factRdf({ ...fact, o: '<http://x/a>…(+9 chars)' }, cite, prefixes)).toBeNull();
  expect(factRdf({ ...fact, o: '<<( ex:a ex:b "c"…(+9 chars) )>>' }, cite, prefixes)).toBeNull();
  // the marker inside a string is text of the data
  expect(factRdf({ ...fact, o: '"x …(+9 chars)"' }, cite, prefixes)).toContain('…(+9 chars)"');
  show([{ ...result.entities[0], facts: [{ ...fact, citation: 1 }] }]);
  const details = card('ex:bio').querySelector('details')!;
  details.open = true;
  details.dispatchEvent(new Event('toggle'));
  flushSync();
  expect(details.querySelector('pre')).toBeNull();
  expect(details.querySelector('[aria-label="Copy RDF"]')).toBeNull();
  expect(details.textContent).toContain('Recall shortened a term of this fact');
});

it('leaves a shortened source and quotation out of the RDF, and says so', () => {
  const [cited] = result.citations;
  const rdf = factRdf(
    result.entities[0].facts[0],
    { ...cited, source: '<https://example.org/long>…(+40 chars)', quote: '"Lorem"…(+40 chars)' },
    prefixes,
  )!;
  expect(rdf).not.toMatch(/prov:wasDerivedFrom|spk:quote|chars/);
  expect(rdf).toContain('# The source is left out because recall shortened it.');
  expect(rdf).toContain('# The quotation is left out because recall shortened it.');
  new ox.Store().load(rdf, { format: 'text/turtle' });
  // a source that is a literal is written as one
  const text = factRdf(result.entities[0].facts[0], { ...cited, source: '"page 4"' }, prefixes)!;
  expect(text).toContain('prov:wasDerivedFrom "page 4"');
  new ox.Store().load(text, { format: 'text/turtle' });
});
