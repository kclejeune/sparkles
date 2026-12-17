import { exploreQuery } from './branches';
import { sparqlIri } from './rdf';

export function readScope(graph?: string, at?: string) {
  return { ...(at ? { at } : {}), ...(graph ? { defaultGraphUris: [graph] } : {}) };
}
export function resourceParams(target: string, iri: string, graph?: string, at?: string) {
  const params = exploreQuery(target, iri);
  if (graph) params.set('graph', graph);
  if (at) params.set('at', at);
  return params;
}
/** Only for Explore's generated SELECT and DESCRIBE statements. */
export function scopedStatement(query: string, graph?: string) {
  if (!graph) return query;
  const from = ' FROM ' + sparqlIri(graph);
  return query.startsWith('DESCRIBE ')
    ? query + from
    : query.replace(' WHERE {', () => from + ' WHERE {');
}
