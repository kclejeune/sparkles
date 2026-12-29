// Entity matches: proposals that several IRIs denote one thing, read from the identity
// graphs of a dataset's matching policy, and the review that decides them. An accepted
// match joins the entities in the policy's resolution map and never asserts `owl:sameAs`
// (docs/API.md "Evidence identities").
import * as api from './api';
import type { Term } from './api';
import { labelsOfBindings, type Lit } from './ontology';
import {
  displayEntity,
  RDF_TYPE,
  shorten,
  sparqlIri,
  toSparql,
  usedPrefixes,
  WELL_KNOWN,
  type PrefixMap,
} from './rdf';
import { splitTarget } from './branches';

const EV = 'urn:x-sparkles:evidence:';
const { rdfs, skos, owl } = WELL_KNOWN;
const LABELS = [
  rdfs + 'label',
  skos + 'prefLabel',
  'http://schema.org/name',
  'https://schema.org/name',
  WELL_KNOWN.foaf + 'name',
];
const ALIASES = [skos + 'altLabel', 'http://schema.org/alternateName', WELL_KNOWN.foaf + 'nick'];
const LINKS = [owl + 'sameAs', skos + 'exactMatch', skos + 'closeMatch', owl + 'differentFrom'];
/** The proposals one page lists, and the most statements it compares. */
export const MATCH_LIMIT = 50;
const STATEMENT_LIMIT = 5000;

export type Disposition = 'accepted' | 'rejected' | 'needsEvidence';
export type MatchPolicy = {
  name: string;
  version: number;
  boundary: string[];
  decisions: string;
};
export type EntityMatch = {
  proposal: string;
  digest: string;
  graph: string;
  entities: string[];
  preferred?: string;
  method?: string;
  methodVersion?: string;
  by?: string;
  /** The current decision under the policy, which a new one supersedes. */
  decision?: { iri: string; disposition: Disposition };
};
/** A statement about an entity of a match, with the graph that holds it. */
export type EntityStatement = { s: string; p: string; o: Term; g?: string };
export type MatchPage = {
  policy: MatchPolicy;
  commit: number;
  matches: EntityMatch[];
  statements: EntityStatement[];
  /** More statements about the entities exist than were read. */
  truncated: boolean;
  /** The accepted and rejected matches are listed too. */
  settled: boolean;
  /** The rows read so far, and where the next page starts when there is one. */
  rows: number;
  next?: number;
};

type Row = Record<string, Term | undefined>;
const text = (t: Term | undefined) => (t && t.type !== 'triple' ? t.value : undefined);

/**
 * One page of the possible matches of a policy, with their current decision. Undecided ones
 * come first, then deferred ones. Accepted and rejected ones are left out before the page is
 * cut, unless `settled` asks for them, so that they never hide a match that waits.
 */
export function matchesQuery(policy: MatchPolicy, settled = false, offset = 0): string {
  return `PREFIX ev: <${EV}>
PREFIX prov: <http://www.w3.org/ns/prov#>
SELECT ?proposal ?digest ?g ?preferred ?method ?version ?by ?decision ?disposition
  (GROUP_CONCAT(DISTINCT STR(?e); separator=" ") AS ?entities)
WHERE {
  VALUES ?g { ${policy.boundary.map(sparqlIri).join(' ')} }
  GRAPH ?g {
    ?proposal a ev:IdentityProposal ; ev:relation ev:PossibleMatch ; ev:entity ?e ;
      ev:recordDigest ?digest .
    OPTIONAL { ?proposal ev:preferredEntity ?preferred }
    OPTIONAL { ?proposal ev:method ?method }
    OPTIONAL { ?proposal ev:methodVersion ?version }
    OPTIONAL { ?proposal prov:wasAttributedTo ?by }
  }
  OPTIONAL {
    GRAPH ${sparqlIri(policy.decisions)} {
      ?decision a ev:ReviewDecision ; ev:target ?proposal ; ev:disposition ?disposition ;
        ev:reviewPolicy ${sparqlIri(`${EV}policy:${policy.name}`)} .
      FILTER NOT EXISTS { ?later ev:supersedes ?decision }
    }
  }
  BIND(COALESCE(?disposition IN (ev:Accepted, ev:Rejected), false) AS ?settled)${
    settled ? '' : '\n  FILTER(!?settled)'
  }
}
GROUP BY ?proposal ?digest ?g ?preferred ?method ?version ?by ?decision ?disposition ?settled
ORDER BY ?settled BOUND(?decision) ?proposal ?g ?digest ?decision ?preferred ?method ?version ?by
LIMIT ${MATCH_LIMIT + 1}
OFFSET ${offset}`;
}

const DISPOSITIONS: Record<string, Disposition> = {
  [EV + 'Accepted']: 'accepted',
  [EV + 'Rejected']: 'rejected',
  [EV + 'NeedsEvidence']: 'needsEvidence',
};

/** The matches of `matchesQuery` rows. A row with fewer than two entities is left out. */
export function matchesOf(rows: Row[]): EntityMatch[] {
  const seen = new Set<string>();
  return rows.flatMap((r) => {
    const proposal = text(r.proposal);
    const digest = text(r.digest);
    const entities = (text(r.entities) ?? '').split(' ').filter(Boolean).sort();
    if (!proposal || !digest || entities.length < 2 || seen.has(proposal)) return [];
    seen.add(proposal);
    const decision = text(r.decision);
    const disposition = DISPOSITIONS[text(r.disposition) ?? ''];
    return [
      {
        proposal,
        digest,
        graph: text(r.g) ?? '',
        entities,
        preferred: text(r.preferred),
        method: text(r.method),
        methodVersion: text(r.version),
        by: text(r.by),
        decision: decision && disposition ? { iri: decision, disposition } : undefined,
      },
    ];
  });
}

/** What the visible graphs state about the entities. */
export function statementsQuery(entities: readonly string[]): string {
  return `SELECT DISTINCT ?s ?p ?o ?g WHERE {
  VALUES ?s { ${entities.map(sparqlIri).join(' ')} }
  { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } }
  FILTER(!STRSTARTS(STR(?p), "${EV}"))
}
LIMIT ${STATEMENT_LIMIT + 1}`;
}

/** The matching policies of a dataset, none when the evidence profile is off. Reading it needs `admin`. */
export async function matchPolicies(ds: string, signal?: AbortSignal): Promise<MatchPolicy[]> {
  const { settings } = await api.json<{
    settings: {
      enabled: boolean;
      matchingPolicies?: Record<string, Omit<MatchPolicy, 'name'>>;
    };
  }>(`/api/v1/datasets/${encodeURIComponent(splitTarget(ds).name)}/settings/evidence`, {
    signal,
    cache: 'no-store',
  });
  if (!settings.enabled) return [];
  return Object.entries(settings.matchingPolicies ?? {}).map(([name, p]) => ({ ...p, name }));
}

/**
 * Read a page of the matches of a policy, and their entities at the same commit. With
 * `after`, read the page that follows it at its commit, and return both together.
 */
export async function readMatches(
  ds: string,
  policy: MatchPolicy,
  {
    settled = false,
    after,
    signal,
  }: { settled?: boolean; after?: MatchPage; signal?: AbortSignal },
): Promise<MatchPage> {
  const offset = after?.next ?? 0;
  const found = await api.query(ds, matchesQuery(policy, settled, offset), {
    signal,
    at: after && `commit:${after.commit}`,
    reasoning: false,
  });
  const commit = after?.commit ?? found.meta.commit;
  if (commit == null) throw new Error('The server did not say which commit it read.');
  // the offset counts rows, and a row need not be a match
  const page = api.bindings(found);
  const known = new Set(after?.matches.map((m) => m.proposal));
  const matches = matchesOf(page.slice(0, MATCH_LIMIT)).filter((m) => !known.has(m.proposal));
  const entities = [...new Set(matches.flatMap((m) => m.entities))];
  const rows = entities.length
    ? await api.select(ds, statementsQuery(entities), {
        signal,
        at: `commit:${commit}`,
        reasoning: false,
      })
    : [];
  return {
    policy,
    commit,
    matches: [...(after?.matches ?? []), ...matches],
    statements: [
      ...(after?.statements ?? []),
      ...rows.slice(0, STATEMENT_LIMIT).flatMap((r) => {
        const [s, p] = [text(r.s), text(r.p)];
        return s && p && r.o ? [{ s, p, o: r.o, g: text(r.g) }] : [];
      }),
    ],
    truncated: !!after?.truncated || rows.length > STATEMENT_LIMIT,
    settled,
    rows: offset + Math.min(page.length, MATCH_LIMIT),
    next: page.length > MATCH_LIMIT ? offset + MATCH_LIMIT : undefined,
  };
}

/**
 * Record a decision. It names the commit, policy version and digest the reviewer saw, so
 * the server refuses it when any of them has changed.
 */
export const decide = (
  ds: string,
  page: Pick<MatchPage, 'policy' | 'commit'>,
  match: EntityMatch,
  disposition: Disposition,
  beforeSend?: () => void,
) =>
  api.json<{ commit: number }>(`/api/v1/datasets/${encodeURIComponent(ds)}/claims/review`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    beforeSend,
    body: JSON.stringify({
      policy: page.policy.name,
      policyVersion: page.policy.version,
      ifHead: page.commit,
      decisions: [
        {
          key: 'match',
          target: match.proposal,
          targetDigest: match.digest,
          disposition,
          ...(match.decision ? { supersedes: match.decision.iri } : {}),
        },
      ],
    }),
  });

// --- what a card shows ----------------------------------------------------------------

export type Agreement = 'same' | 'different' | 'partial';
export type AttributeRow = { p: string; values: Term[][]; agreement: Agreement };
export type MatchView = {
  /**
   * The entity that this proposal puts first, in every row of values too. The policy selects
   * the representative of a whole cluster of accepted matches, which can be another entity.
   */
  proposed: string;
  entities: string[];
  labels: Map<string, Lit[]>;
  aliases: string[];
  attributes: AttributeRow[];
  /** The attributes every entity states, and how many of them agree. */
  shared: number;
  agreeing: number;
  /** Statements that already link the entities, as N-Quads or N-Triples. */
  links: EntityStatement[];
};

/** Values agree when their text does, whatever its case, language or spacing. */
const comparable = (t: Term) =>
  t.type === 'literal' ? t.value.normalize('NFKC').trim().toLowerCase() : toSparql(t);

/** Compare the entities of a match attribute by attribute. */
export function viewMatch(match: EntityMatch, statements: readonly EntityStatement[]): MatchView {
  const proposed = match.preferred ?? [...match.entities].sort()[0];
  const entities = [proposed, ...match.entities.filter((e) => e !== proposed)];
  const members = new Set(entities);
  const own = statements.filter((x) => members.has(x.s));
  const labels = labelsOfBindings(
    LABELS.flatMap((p) => own.filter((x) => x.p === p && x.o.type === 'literal')).map(
      (x) =>
        ({
          s: { type: 'uri', value: x.s },
          p: { type: 'uri', value: x.p },
          l: x.o,
        }) as never,
    ),
  );
  const names = own
    .filter((x) => x.o.type === 'literal' && [...LABELS, ...ALIASES].includes(x.p))
    .map((x) => text(x.o)!);
  const shownName = labels.get(proposed)?.[0]?.['@value'];
  const skip = new Set([...LINKS, ...ALIASES]);
  const attributes: AttributeRow[] = [];
  for (const p of [...new Set(own.map((x) => x.p))].filter((p) => !skip.has(p))) {
    const values = entities.map((e) => [
      ...new Map(
        own.filter((x) => x.s === e && x.p === p).map((x) => [toSparql(x.o), x.o]),
      ).values(),
    ]);
    const sets = values.map((v) => new Set(v.map(comparable)));
    const agreement: Agreement = sets.some((s) => !s.size)
      ? 'partial'
      : [...sets[0]].some((v) => sets.every((s) => s.has(v)))
        ? 'same'
        : 'different';
    attributes.push({ p, values, agreement });
  }
  const order = { different: 0, same: 1, partial: 2 };
  const head = (p: string) => (LABELS.includes(p) ? 0 : p === RDF_TYPE ? 1 : 2);
  attributes.sort(
    (a, b) =>
      head(a.p) - head(b.p) ||
      order[a.agreement] - order[b.agreement] ||
      (a.p < b.p ? -1 : a.p > b.p ? 1 : 0),
  );
  const shared = attributes.filter((a) => a.agreement !== 'partial');
  return {
    proposed,
    entities,
    labels,
    aliases: [...new Set(names)].filter((n) => n !== shownName),
    attributes,
    shared: shared.length,
    agreeing: shared.filter((a) => a.agreement === 'same').length,
    links: own.filter((x) => LINKS.includes(x.p) && x.o.type === 'uri' && members.has(x.o.value)),
  };
}

export const entityName = (iri: string, view: MatchView, prefixes: PrefixMap) =>
  displayEntity(iri, prefixes, view.labels.get(iri));

/** The proposal, and the links the data already holds, in RDF. */
export function matchRdf(match: EntityMatch, view: MatchView, prefixes: PrefixMap): string {
  const name = (iri: string) => shorten(iri, WELL_KNOWN) ?? shorten(iri, prefixes) ?? `<${iri}>`;
  const about = [
    'a ev:IdentityProposal',
    'ev:relation ev:PossibleMatch',
    `ev:entity ${view.entities.map(name).join(', ')}`,
  ];
  if (match.preferred) about.push(`ev:preferredEntity ${name(match.preferred)}`);
  if (match.method) about.push(`ev:method ${name(match.method)}`);
  if (match.methodVersion) about.push(`ev:methodVersion ${JSON.stringify(match.methodVersion)}`);
  if (match.by) about.push(`prov:wasAttributedTo ${name(match.by)}`);
  about.push(`ev:recordDigest ${JSON.stringify(match.digest)}`);
  const seen = new Set<string>();
  const links = view.links.flatMap((l) => {
    const triple = `${name(l.s)} ${name(l.p)} ${name(text(l.o)!)}`;
    const line = l.g ? `GRAPH ${name(l.g)} { ${triple} }` : `${triple} .`;
    return seen.has(line) || !seen.add(line) ? [] : [line];
  });
  const proposal = `GRAPH ${name(match.graph)} {\n  <${match.proposal}> ${about.join(' ;\n    ')} .\n}`;
  const body = [...links, proposal].join('\n');
  const known: PrefixMap = { ...prefixes, ...WELL_KNOWN, ev: EV };
  const used = [...usedPrefixes(body)].filter((p) => known[p] != null).sort();
  return `${used.map((p) => `PREFIX ${p}: <${known[p]}>`).join('\n')}\n\n${body}`;
}
