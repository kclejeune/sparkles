import * as api from '$lib/api';
import { validIri, type AxiomItem, type Selection } from '$lib/ontology';
import type { WritePreview } from '$lib/validation-overlay';

export type Refactor = 'rename' | 'merge' | 'deprecate' | 'delete' | 'move';
export function refactorBody(
  graph: string | null,
  op: Refactor,
  iri: string,
  destination: string,
  text: string,
) {
  const scope = { graph: graph ?? 'default', imports: false };
  if (op === 'move') {
    const axioms = text
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (!axioms.length || !validIri(destination) || graph === destination)
      throw new Error('Enter a different target graph and at least one axiom.');
    return { ...scope, refactor: { op, target: destination, axioms } };
  }
  if (!validIri(iri)) throw new Error('Enter an absolute source IRI.');
  if (op === 'delete') return { ...scope, refactor: { op, iri } };
  if (!validIri(destination) || iri === destination)
    throw new Error('Enter a different absolute replacement IRI.');
  return { ...scope, refactor: { op, iri, replacement: destination } };
}
export type Plan = {
  target: string;
  etag: string;
  commit: number;
  body: ReturnType<typeof refactorBody>;
};
export const endpoint = (target: string) => `/$/ontology/${encodeURIComponent(target)}`;
export const post = (data: unknown, signal?: AbortSignal) => ({
  method: 'POST',
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(data),
  signal,
});
export function refactor(plan: Plan, dry: boolean, signal?: AbortSignal) {
  const opts = post(plan.body, signal);
  return api.json<WritePreview | Record<string, unknown>>(
    endpoint(plan.target) + '/axioms?' + (dry ? 'dryRun=true&changes=50' : 'receipt=true'),
    {
      ...opts,
      headers: { ...opts.headers, 'If-Match': plan.etag },
    },
  );
}

export type DocumentResult = { manchester: string; ofn: string; axioms: AxiomItem[] };
export type Edge = {
  source: string;
  target: string;
  kind: string;
  property?: string;
  inverse?: boolean;
  count?: number;
};
export type Diagram = {
  commit: number;
  nodes: { iri: string; kinds: string[] }[];
  edges: Edge[];
  truncated: boolean;
};
type Side = { edges: Edge[]; truncated: boolean };
type Change = { manchester: string; effect: 'effectual' | 'ineffectual' | 'unknown' };
export type SemanticDiff = {
  from: number;
  to: number;
  added: Change[];
  removed: Change[];
  truncated: boolean;
  hierarchy: { added: Side; removed: Side; complete: boolean };
};
export type ClassificationResult = {
  commit: number;
  consistent?: boolean;
  consistency?: string;
  complete?: boolean;
  axioms?: string[];
  unsatisfiable?: string[];
  support?: { manchester: string }[];
  goal?: AxiomItem;
};
export function selector(sel: Selection) {
  return { graph: sel.graph ?? 'default', imports: String(sel.imports) };
}
