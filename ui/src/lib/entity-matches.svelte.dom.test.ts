import ox from 'oxigraph';
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import * as api from './api';
import type { Term } from './api';
import EntityMatches from './components/EntityMatches.svelte';
import { iriForm } from './iri-form.svelte';
import {
  matchesOf,
  matchesQuery,
  statementsQuery,
  viewMatch,
  type MatchPolicy,
} from './entity-resolution';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/api', async (original) => ({
  ...(await original<typeof api>()),
  json: vi.fn(),
  query: vi.fn(),
  select: vi.fn(),
}));

const target = document.body;
let component: object | undefined;
const policy: MatchPolicy = {
  name: 'people',
  version: 3,
  boundary: ['urn:g:identity'],
  decisions: 'urn:g:decisions',
};
const prefixes = {
  crm: 'https://example.org/crm/',
  hr: 'https://example.org/hr/',
  ex: 'http://example.org/',
};
const digest = `sha256:${'a'.repeat(64)}`;
const data = `PREFIX ev: <urn:x-sparkles:evidence:>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX crm: <https://example.org/crm/>
PREFIX hr: <https://example.org/hr/>
PREFIX ex: <http://example.org/>
hr:ana rdfs:label "Ana Lima"@en ; skos:altLabel "A. Lima" ; ex:email "ana@example.org" ; ex:city "Lisbon" ; ex:badge 7 .
crm:1042 rdfs:label "ana lima" ; ex:email "ANA@example.org" ; ex:city "Porto" .
GRAPH <urn:g:links> { crm:1042 skos:exactMatch hr:ana }
GRAPH <urn:g:identity> {
  <urn:p1> a ev:IdentityProposal ; ev:relation ev:PossibleMatch ; ev:entity crm:1042, hr:ana ;
    ev:preferredEntity hr:ana ; ev:recordDigest "${digest}" ; prov:wasAttributedTo ex:matcher .
  <urn:p2> a ev:IdentityProposal ; ev:relation ev:PossibleMatch ; ev:entity crm:1, crm:2 ;
    ev:recordDigest "${digest}" .
  <urn:p3> a ev:IdentityProposal ; ev:relation ev:DistinctEntities ; ev:entity crm:1, crm:3 ;
    ev:recordDigest "${digest}" .
}
GRAPH <urn:g:decisions> {
  <urn:d1> a ev:ReviewDecision ; ev:target <urn:p2> ; ev:disposition ev:Accepted ;
    ev:reviewPolicy <urn:x-sparkles:evidence:policy:people> .
  <urn:d2> a ev:ReviewDecision ; ev:target <urn:p2> ; ev:disposition ev:Rejected ;
    ev:reviewPolicy <urn:x-sparkles:evidence:policy:people> ; ev:supersedes <urn:d1> .
  <urn:d3> a ev:ReviewDecision ; ev:target <urn:p1> ; ev:disposition ev:Rejected ;
    ev:reviewPolicy <urn:x-sparkles:evidence:policy:other> .
}`;

/** Run a query on the data, so that the query text itself is tested. */
function run(q: string): Record<string, Term | undefined>[] {
  const store = new ox.Store();
  store.load(data, { format: 'application/trig' });
  return (store.query(q) as Map<string, ox.Term>[]).map((row) =>
    Object.fromEntries(
      [...row].map(([k, t]): [string, Term] => [
        k,
        t.termType === 'NamedNode'
          ? { type: 'uri', value: t.value }
          : {
              type: 'literal',
              value: t.value,
              datatype: (t as ox.Literal).datatype.value,
              'xml:lang': (t as ox.Literal).language || undefined,
            },
      ]),
    ),
  );
}

async function show(canWrite = true) {
  component = mount(EntityMatches, { target, props: { ds: 'org', prefixes, canWrite } });
  await vi.waitFor(() => {
    flushSync();
    expect(target.querySelector('.spinner')).toBeNull();
  });
}
const cards = () => [...target.querySelectorAll('article')];
const button = (name: string, el: Element = target) =>
  [...el.querySelectorAll('button')].find((b) => b.textContent?.trim() === name)!;

beforeEach(() => {
  iriForm.update('label', ['en']);
  vi.mocked(api.json).mockImplementation(async (path: string) =>
    path.endsWith('/settings/evidence')
      ? { settings: { enabled: true, matchingPolicies: { people: policy } } }
      : { commit: 9 },
  );
  vi.mocked(api.query).mockImplementation(async (_, q) => {
    const rows = run(q);
    const vars = [...new Set(rows.flatMap((r) => Object.keys(r)))];
    return {
      queryType: 'SELECT',
      vars,
      rows: rows.map((r) => vars.map((v) => r[v] ?? null)),
      meta: { commit: 8 },
    } as never;
  });
  vi.mocked(api.select).mockImplementation(async (_, q) => run(q));
});
afterEach(async () => {
  iriForm.setRaw(false);
  if (component) await unmount(component);
  component = undefined;
  target.replaceChildren();
  vi.clearAllMocks();
});

it('reads possible matches with the current decision of this policy only', () => {
  const found = matchesOf(run(matchesQuery(policy)));
  expect(found.map((m) => [m.proposal, m.decision])).toEqual([
    ['urn:p1', undefined],
    ['urn:p2', { iri: 'urn:d2', disposition: 'rejected' }],
  ]);
  expect(found[0]).toMatchObject({
    digest,
    entities: ['https://example.org/crm/1042', 'https://example.org/hr/ana'],
    preferred: 'https://example.org/hr/ana',
  });
});

it('compares attributes by value and counts only those both entities state', () => {
  const [match] = matchesOf(run(matchesQuery(policy)));
  const statements = run(statementsQuery(match.entities)).map((r) => ({
    s: (r.s as { value: string }).value,
    p: (r.p as { value: string }).value,
    o: r.o!,
    g: (r.g as { value: string } | undefined)?.value,
  }));
  const view = viewMatch(match, statements);
  expect(view.canonical).toBe('https://example.org/hr/ana');
  expect(view.aliases).toEqual(expect.arrayContaining(['A. Lima', 'ana lima']));
  expect(view.attributes.map((a) => [a.p.split(/[#/]/).pop(), a.agreement])).toEqual([
    ['label', 'same'],
    ['city', 'different'],
    ['email', 'same'],
    ['badge', 'partial'],
  ]);
  expect([view.agreeing, view.shared]).toEqual([2, 3]);
  expect(view.links).toHaveLength(1);
  // with no preferred entity the smallest IRI stands for the others, as on the server
  expect(viewMatch({ ...match, preferred: undefined }, statements).canonical).toBe(
    'https://example.org/crm/1042',
  );
});

it('shows a readable card and keeps the RDF behind its disclosure', async () => {
  await show();
  expect(cards()).toHaveLength(1);
  const [card] = cards();
  expect(card.querySelector('h3')?.textContent).toBe('Ana Lima');
  expect(card.querySelector('.score')?.textContent).toContain('2 of 3 shared attributes agree');
  expect(card.querySelector('[role=meter]')?.getAttribute('aria-valuenow')).toBe('2');
  expect(card.querySelector('tr.different')?.textContent).toMatch(/city.*Lisbon.*Porto/s);
  expect(card.querySelectorAll('.btn.primary')).toHaveLength(1);
  expect(card.textContent).not.toContain('skos:exactMatch');
  const details = card.querySelector('details')!;
  expect(details.querySelector('summary')?.textContent).toBe('Underlying RDF links & evidence');
  details.open = true;
  details.dispatchEvent(new Event('toggle'));
  flushSync();
  const rdf = details.querySelector('pre')!.textContent!;
  expect(rdf).toContain('GRAPH <urn:g:links> { crm:1042 skos:exactMatch hr:ana }');
  expect(rdf).toContain('ev:entity hr:ana, crm:1042');
  // what the disclosure shows is RDF that parses
  const store = new ox.Store();
  store.load(rdf, { format: 'application/trig' });
  expect(store.size).toBe(8);
});

it.each([
  ['Merge', 'accepted'],
  ['Keep separate', 'rejected'],
  ['Defer', 'needsEvidence'],
])('%s records the decision %s against what was read', async (name, disposition) => {
  await show();
  button(name).click();
  await vi.waitFor(() => expect(api.query).toHaveBeenCalledTimes(2));
  const call = vi.mocked(api.json).mock.calls.find(([p]) => p.endsWith('/claims/review'))!;
  expect(JSON.parse(String(call[1]?.body))).toEqual({
    policy: 'people',
    policyVersion: 3,
    ifHead: 8,
    decisions: [{ key: 'match', target: 'urn:p1', targetDigest: digest, disposition }],
  });
});

it('supersedes an earlier decision, which Show decided brings back', async () => {
  await show();
  target.querySelector<HTMLInputElement>('input[type=checkbox]')!.click();
  flushSync();
  const second = cards()[1];
  expect(second.querySelector('header')?.textContent).toContain('kept separate');
  expect(button('Keep separate', second).disabled).toBe(true);
  button('Merge', second).click();
  await vi.waitFor(() => expect(api.query).toHaveBeenCalledTimes(2));
  const call = vi.mocked(api.json).mock.calls.find(([p]) => p.endsWith('/claims/review'))!;
  expect(JSON.parse(String(call[1]?.body)).decisions[0].supersedes).toBe('urn:d2');
});

it('explains a refused decision and reads the matches again', async () => {
  await show();
  vi.mocked(api.json).mockImplementation(async (path: string) => {
    if (path.endsWith('/claims/review')) throw new api.ApiError(409, 'The branch head moved');
    return { settings: { enabled: true, matchingPolicies: { people: policy } } };
  });
  button('Merge').click();
  await vi.waitFor(() => {
    flushSync();
    expect(target.querySelector('[role=alert]')?.textContent).toContain('The branch head moved');
    expect(api.query).toHaveBeenCalledTimes(2);
    expect(button('Merge').disabled).toBe(false);
  });
});

it('offers no decision without write access, and says when there is no policy', async () => {
  await show(false);
  expect(button('Merge').disabled).toBe(true);
  await unmount(component!);
  vi.mocked(api.json).mockResolvedValue({ settings: { enabled: false } });
  await show();
  expect(target.textContent).toContain('no matching policy');
});
