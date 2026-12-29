import ox from 'oxigraph';
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import * as api from './api';
import type { Term } from './api';
import type { Whoami } from './auth';
import { auth } from './auth.svelte';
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

/** More statements for one test. */
let extra = '';
/** Run a query on the data, so that the query text itself is tested. */
function run(q: string): Record<string, Term | undefined>[] {
  const store = new ox.Store();
  store.load(data + extra, { format: 'application/trig' });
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

const settle = () =>
  vi.waitFor(() => {
    flushSync();
    expect(target.querySelector('.spinner')).toBeNull();
  });
async function show(props: { canWrite?: boolean; scope?: { at?: string; graph?: string } } = {}) {
  component = mount(EntityMatches, { target, props: { ds: 'org', prefixes, ...props } });
  await settle();
}
const caller = (name: string, level: 'admin' | 'write' = 'admin') =>
  ({
    authEnabled: true,
    principal: { kind: 'user', name },
    method: 'session',
    server: [],
    datasets: { org: level },
    canMintTokens: false,
    logout: true,
  }) as Whoami;
const cards = () => [...target.querySelectorAll('article')];
const button = (name: string, el: Element = target) =>
  [...el.querySelectorAll('button')].find((b) => b.textContent?.trim() === name)!;

beforeEach(() => {
  extra = '';
  auth.who = caller('ana');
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
  const found = matchesOf(run(matchesQuery(policy, true)));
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
  expect(view.proposed).toBe('https://example.org/hr/ana');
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
  expect(viewMatch({ ...match, preferred: undefined }, statements).proposed).toBe(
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
  ['Accept match', 'accepted'],
  ['Reject match', 'rejected'],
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
  await vi.waitFor(() => {
    flushSync();
    expect(cards()).toHaveLength(2);
  });
  const second = cards()[1];
  expect(second.querySelector('header')?.textContent).toContain('rejected');
  expect(button('Reject match', second).disabled).toBe(true);
  button('Accept match', second).click();
  await vi.waitFor(() => expect(api.query).toHaveBeenCalledTimes(3));
  const call = vi.mocked(api.json).mock.calls.find(([p]) => p.endsWith('/claims/review'))!;
  expect(JSON.parse(String(call[1]?.body)).decisions[0].supersedes).toBe('urn:d2');
});

it('explains a refused decision and reads the matches again', async () => {
  await show();
  vi.mocked(api.json).mockImplementation(async (path: string) => {
    if (path.endsWith('/claims/review')) throw new api.ApiError(409, 'The branch head moved');
    return { settings: { enabled: true, matchingPolicies: { people: policy } } };
  });
  button('Accept match').click();
  await vi.waitFor(() => {
    flushSync();
    expect(target.querySelector('[role=alert]')?.textContent).toContain('The branch head moved');
    expect(api.query).toHaveBeenCalledTimes(2);
    expect(button('Accept match').disabled).toBe(false);
  });
});

it('offers no decision without write access, and says when there is no policy', async () => {
  await show({ canWrite: false });
  expect(button('Accept match').disabled).toBe(true);
  await unmount(component!);
  vi.mocked(api.json).mockResolvedValue({ settings: { enabled: false } });
  await show();
  expect(target.textContent).toContain('no matching policy');
});

const policies = { people: policy, staff: { ...policy, name: 'staff' } };
/** Answer the reads, and hold every decision until the test releases it. */
function holdDecisions() {
  const held: PromiseWithResolvers<unknown>[] = [];
  vi.mocked(api.json).mockImplementation((path: string) => {
    if (path.endsWith('/settings/evidence'))
      return Promise.resolve({ settings: { enabled: true, matchingPolicies: policies } });
    held.push(Promise.withResolvers());
    return held[held.length - 1].promise as never;
  });
  return held;
}
const reviews = () =>
  vi
    .mocked(api.json)
    .mock.calls.filter(([p]) => p.endsWith('/claims/review'))
    .map(([, init]) => JSON.parse(String(init?.body)).policy);

it.each(['answers', 'fails'])(
  'takes further decisions when a policy was switched before a decision %s',
  async (how) => {
    const held = holdDecisions();
    await show();
    button('Accept match').click();
    flushSync();
    expect(button('Reject match').disabled).toBe(true);
    button('staff').click();
    await vi.waitFor(() => {
      flushSync();
      expect(target.querySelector('[role=note]')?.textContent).toContain('policy staff');
    });
    // the first decision is still on its way
    expect(button('Reject match').disabled).toBe(true);
    if (how === 'answers') held[0].resolve({ commit: 9 });
    else held[0].reject(new api.ApiError(500, 'Broken'));
    await vi.waitFor(() => {
      flushSync();
      expect(button('Reject match').disabled).toBe(false);
    });
    // the failure of the other policy's decision is not shown on this policy's card
    expect(target.querySelector('[role=alert]')).toBeNull();
    button('Reject match').click();
    await vi.waitFor(() => expect(reviews()).toEqual(['people', 'staff']));
  },
);

/** Hold the next read of the policies until the test releases it. */
function holdPolicies() {
  const held = Promise.withResolvers<unknown>();
  vi.mocked(api.json).mockImplementationOnce(() => held.promise as never);
  return held;
}
const DECISIONS = ['Accept match', 'Reject match', 'Defer'];

it('takes no decision on the last policy while the matches of the next are read', async () => {
  holdDecisions();
  await show();
  const read = holdPolicies();
  const accept = button('Accept match');
  button('staff').click();
  // the choice counts at once, before the page is drawn again
  accept.click();
  flushSync();
  expect(target.querySelector('[role=note]')?.textContent).toContain('policy people');
  for (const name of DECISIONS) {
    expect(button(name).disabled).toBe(true);
    button(name).click();
  }
  expect(reviews()).toEqual([]);
  read.resolve({ settings: { enabled: true, matchingPolicies: policies } });
  await vi.waitFor(() => {
    flushSync();
    expect(target.querySelector('[role=note]')?.textContent).toContain('policy staff');
  });
  expect(button('Accept match').disabled).toBe(false);
  button('Accept match').click();
  await vi.waitFor(() => expect(reviews()).toEqual(['staff']));
});

it('takes decisions on the policy it falls back to when the chosen one is gone', async () => {
  holdDecisions();
  await show();
  const read = holdPolicies();
  button('staff').click();
  flushSync();
  expect(button('Accept match').disabled).toBe(true);
  read.resolve({ settings: { enabled: true, matchingPolicies: { people: policy } } });
  await vi.waitFor(() => {
    flushSync();
    expect(button('Accept match').disabled).toBe(false);
  });
  button('Accept match').click();
  await vi.waitFor(() => expect(reviews()).toEqual(['people']));
});

it('drops what one caller read as soon as another takes over or loses admin access', async () => {
  await show();
  expect(target.textContent).toContain('Lisbon');
  // the next caller's read has not answered yet
  const slow = Promise.withResolvers<never>();
  vi.mocked(api.json).mockImplementation(() => slow.promise);
  auth.who = caller('ben');
  flushSync();
  expect(cards()).toHaveLength(0);
  expect(target.textContent).not.toMatch(/Lisbon|people/);
  auth.who = caller('ben', 'write');
  flushSync();
  expect(target.querySelector('.error-box')?.textContent).toContain('needs admin access');
  // the answer of the read that began with admin access changes nothing
  slow.resolve({ settings: { enabled: true, matchingPolicies: { people: policy } } } as never);
  await new Promise((r) => setTimeout(r));
  flushSync();
  expect(cards()).toHaveLength(0);
  expect(api.query).toHaveBeenCalledTimes(1);
});

it('reads nothing without admin access', async () => {
  auth.who = caller('ben', 'write');
  await show();
  expect(target.textContent).toContain('needs admin access');
  expect(api.json).not.toHaveBeenCalled();
});

it('binds a pending decision to the caller who made it', async () => {
  const held = holdDecisions();
  await show();
  button('Accept match').click();
  flushSync();
  const init = vi.mocked(api.json).mock.calls.find(([p]) => p.endsWith('/claims/review'))![1]!;
  expect(() => init.beforeSend!()).not.toThrow();
  auth.who = caller('ben');
  // a request that has not left yet is stopped, and one that has frees the next caller
  expect(() => init.beforeSend!()).toThrow();
  await settle();
  expect(button('Accept match').disabled).toBe(false);
  button('Reject match').click();
  flushSync();
  held[0].resolve({ commit: 9 });
  await new Promise((r) => setTimeout(r));
  flushSync();
  // the old answer does not release the new caller's decision
  expect(button('Accept match').disabled).toBe(true);
  held[1].resolve({ commit: 10 });
  await vi.waitFor(() => {
    flushSync();
    expect(button('Accept match').disabled).toBe(false);
  });
});

const proposals = (from: number, count: number, disposition?: string) =>
  Array.from({ length: count }, (_, i) => {
    const n = String(from + i).padStart(3, '0');
    return `GRAPH <urn:g:identity> { <urn:a${n}> a ev:IdentityProposal ; ev:relation ev:PossibleMatch ;
      ev:entity crm:x${n}, crm:y${n} ; ev:recordDigest "${digest}" }
    ${
      disposition
        ? `GRAPH <urn:g:decisions> { <urn:e${n}> a ev:ReviewDecision ; ev:target <urn:a${n}> ;
      ev:disposition ev:${disposition} ; ev:reviewPolicy <urn:x-sparkles:evidence:policy:people> }`
        : ''
    }`;
  }).join('\n');

it('lists a deferred match behind more settled ones than a page holds', async () => {
  extra = proposals(0, 60, 'Accepted') + proposals(100, 1, 'NeedsEvidence');
  expect(matchesOf(run(matchesQuery(policy))).map((m) => m.proposal)).toEqual([
    'urn:p1',
    'urn:a100',
  ]);
  await show();
  expect(cards()).toHaveLength(2);
  expect(cards()[1].querySelector('header')?.textContent).toContain('deferred');
  expect(button('Load more')).toBeUndefined();
});

it('pages through the review history at one commit', async () => {
  extra = proposals(0, 60, 'Accepted');
  await show();
  target.querySelector<HTMLInputElement>('input[type=checkbox]')!.click();
  await vi.waitFor(() => {
    flushSync();
    expect(cards()).toHaveLength(50);
  });
  button('Load more').click();
  await vi.waitFor(() => {
    flushSync();
    expect(cards()).toHaveLength(62);
  });
  expect(vi.mocked(api.query).mock.lastCall![2]).toMatchObject({ at: 'commit:8' });
  expect(button('Load more')).toBeUndefined();
  // a decision keeps the pages that were open
  button('Accept match', cards()[0]).click();
  await vi.waitFor(() => expect(api.query).toHaveBeenCalledTimes(5));
  await settle();
  expect(cards()).toHaveLength(62);
});

it('says that it reviews the head, and records nothing from a page of an earlier commit', async () => {
  await show();
  const note = () => target.querySelector('[role=note]')!.textContent!.replace(/\s+/g, ' ');
  expect(note()).toContain('Live review of the policy people at the head of org');
  expect(note()).not.toContain('limited');
  await unmount(component!);
  await show({ scope: { at: 'commit:5', graph: 'urn:g' } });
  expect(note()).toContain('limited to urn:g at commit:5');
  for (const name of ['Accept match', 'Reject match', 'Defer'])
    expect(button(name).disabled).toBe(true);
});

it('speaks of the proposal and not of the whole cluster', async () => {
  await show();
  const text = target.textContent!;
  expect(text).not.toMatch(/canonical|Merge|separate/);
  expect(cards()[0].querySelector('.badge.info')?.textContent).toBe('proposed');
  extra = proposals(100, 1);
  await unmount(component!);
  await show();
  // a proposal that prefers no entity proposes no representative
  expect(cards()[0].querySelector('h3')?.textContent).toContain('x100');
  expect(cards()[0].querySelector('.badge.info')).toBeNull();
});

it('shows the quiet unavailable note only when policy discovery fails with 404 or 501', async () => {
  for (const status of [404, 501]) {
    vi.mocked(api.json).mockRejectedValueOnce(new api.ApiError(status, 'Not found'));
    await show();
    expect(target.querySelector('.error-box')).toBeNull();
    expect(target.querySelector('p.faint')?.textContent).toBe(
      'Entity matching is not available on this server.',
    );
    await unmount(component!);
    component = undefined;
  }

  vi.mocked(api.json).mockRejectedValueOnce(new api.ApiError(500, 'Settings store failed'));
  await show();
  expect(target.querySelector('.error-box')?.textContent).toContain('Settings store failed');
  expect(target.textContent).not.toContain('not available on this server');
  await unmount(component!);
  component = undefined;

  vi.mocked(api.query).mockRejectedValueOnce(new api.ApiError(404, 'Branch not found'));
  await show();
  expect(target.querySelector('.error-box')?.textContent).toContain('Branch not found');
  expect(target.textContent).not.toContain('not available on this server');
});
