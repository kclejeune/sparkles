import * as api from '$lib/api';
import { sparqlIri as iri } from '$lib/rdf';
import {
  ANY_GRAPH,
  ConceptTree,
  childrenQuery,
  rootsQuery,
  inGraph,
  SKOS,
  labelMap,
  labelsQuery,
  MAPPINGS,
  type Label,
  type SearchHit,
} from '$lib/skos';
import { searchEntities, inferenceNotice } from './search';

const PAGE = 200;
export class PagedConceptTree extends ConceptTree {
  private next = new Set<string>();
  clipped(parent: string | null) {
    const key = parent ?? '';
    if (!this.next.has(key)) return null;
    const shown = parent ? (this.children.get(parent)?.length ?? 0) : this.roots.length;
    return { shown, total: Math.max(shown + 1, this.counts.get(key) ?? 0) };
  }
  async read(
    target: string,
    graph: string | null,
    scheme: string | null,
    parent: string | null,
    at?: string,
  ) {
    const before = parent ? (this.children.get(parent) ?? []) : this.roots;
    const query = parent ? childrenQuery([parent], graph) : rootsQuery(scheme, graph);
    // Both builders end in a legacy LIMIT. Preserve their stable IRI ordering.
    const rows = await api.select(
      target,
      query.replace(/LIMIT \d+$/, `LIMIT ${PAGE + 1} OFFSET ${before.length}`),
      { at, nocache: true },
    );
    const page = rows.slice(0, PAGE);
    const key = parent ?? '';
    if (rows.length > PAGE) this.next.add(key);
    else this.next.delete(key);
    if (parent) {
      const count = this.counts.get(parent);
      this.addChildren([parent], page);
      this.children.set(parent, [...new Set([...before, ...(this.children.get(parent) ?? [])])]);
      if (count != null) this.counts.set(parent, count);
    } else {
      const top = this.top;
      this.setRoots(page);
      this.roots = [...new Set([...before, ...this.roots])];
      for (const id of top) this.top.add(id);
    }
    return page.flatMap((r) => (r.c?.type === 'uri' ? [r.c.value] : []));
  }
}

export async function conceptSearch(
  target: string,
  q: string,
  o: {
    graph: string | null;
    scheme: string | null;
    lang?: string;
    at?: string | null;
    inferences?: boolean;
    signal: AbortSignal;
    offset?: number;
  },
) {
  // The ontology route takes repeated concrete graph names. Omitting graph
  // selects only the default graph, and '*' is a SPARQL helper sentinel.
  let graph: string | null | string[] = o.graph;
  if (graph === ANY_GRAPH) {
    const query = `SELECT DISTINCT ?g WHERE { GRAPH ?g {
      { ?c a <${SKOS}Concept> } UNION { ?s a <${SKOS}ConceptScheme> }
      UNION { ?c <${SKOS}inScheme> ?s } UNION { ?c <${SKOS}topConceptOf> ?s }
      UNION { ?s <${SKOS}hasTopConcept> ?c }
    } } ORDER BY ?g`;
    const rows = await api.select(target, query, {
      signal: o.signal,
      at: o.at ?? undefined,
      nocache: true,
    });
    graph = ['default', ...rows.flatMap((r) => (r.g?.type === 'uri' ? [r.g.value] : []))];
  }
  const page = await searchEntities(target, q, {
    graph,
    imports: false,
    kind: ['concept'],
    at: o.at,
    lang: o.lang ? [o.lang] : undefined,
    inferences: o.inferences,
    signal: o.signal,
    limit: 50,
    offset: o.offset,
  });
  let matches = page.results.filter(
    (h) =>
      !o.lang ||
      h.match.lang?.toLowerCase().split('-').slice(0, o.lang.split('-').length).join('-') ===
        o.lang.toLowerCase(),
  );
  if (o.scheme && matches.length) {
    const values = matches.map((h) => iri(h.iri)).join(' ');
    const predicate = `(<${SKOS}inScheme>|<${SKOS}topConceptOf>|^<${SKOS}hasTopConcept>)`;
    const pattern = `VALUES ?c { ${values} } ?c ${predicate} ${iri(o.scheme)}`;
    const rows = await api.select(
      target,
      `SELECT DISTINCT ?c WHERE { ${inGraph(o.graph, pattern)} }`,
      { at: o.at ?? undefined, nocache: true, signal: o.signal },
    );
    const allowed = new Set(rows.map((r) => r.c?.value));
    matches = matches.filter((h) => allowed.has(h.iri));
  }
  const hits: SearchHit[] = matches.map((h) => ({
    iri: h.iri,
    kind: h.match.property?.endsWith('hiddenLabel')
      ? 'hidden'
      : h.match.property?.endsWith('altLabel')
        ? 'alt'
        : 'pref',
    label: { value: h.match.text, lang: h.match.lang ?? '' },
  }));
  return { hits, next: page.next, notice: o.inferences ? inferenceNotice(page) : '' };
}

export type Inverse = { iri: string; property: string; dataset: string };
export function incoming(rows: Record<string, api.Term | undefined>[], dataset: string): Inverse[] {
  return rows.flatMap(({ dir, p, o }) =>
    dir?.value === 'in' &&
    o?.type === 'uri' &&
    p?.type === 'uri' &&
    p.value.startsWith(SKOS) &&
    MAPPINGS.includes(p.value.slice(SKOS.length))
      ? [{ iri: o.value, property: p.value.slice(SKOS.length), dataset }]
      : [],
  );
}
export async function remoteMappings(
  dataset: string,
  subject: string,
  targets: string[],
  signal: AbortSignal,
) {
  const props = MAPPINGS.map((m) => iri(SKOS + m)).join(' ');
  const pattern = `VALUES ?p { ${props} } ?o ?p ${iri(subject)} FILTER(isIRI(?o)) BIND("in" AS ?dir)`;
  const links = incoming(
    await api.select(
      dataset,
      `SELECT DISTINCT ?o ?p ?dir WHERE { ${inGraph(ANY_GRAPH, pattern)} }`,
      { signal, nocache: true },
    ),
    dataset,
  );
  const ids = [...new Set([...targets, ...links.map((l) => l.iri)])];
  const labels = new Map<string, Label[]>();
  for (let i = 0; i < ids.length; i += 200) {
    const rows = await api.select(dataset, labelsQuery(ids.slice(i, i + 200), ANY_GRAPH), {
      signal,
      nocache: true,
    });
    for (const [id, lits] of labelMap(rows)) labels.set(id, lits);
  }
  return { links, labels };
}
