import * as api from '$lib/api';
import { isPreview, validIri, type AxiomItem, type Selection } from '$lib/ontology';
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
    if (
      !axioms.length ||
      (destination !== 'default' && !validIri(destination)) ||
      scope.graph === destination
    )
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
export const endpoint = (target: string) =>
  `/api/v1/datasets/${encodeURIComponent(target)}/ontology`;
export const post = (data: unknown, signal?: AbortSignal) => ({
  method: 'POST',
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(data),
  signal,
});
export async function refactor(plan: Plan, dry: boolean, signal?: AbortSignal) {
  const opts = post(plan.body, signal);
  try {
    return await api.json<WritePreview | Record<string, unknown>>(
      endpoint(plan.target) + '/axioms?' + (dry ? 'dryRun=true&changes=50' : 'receipt=true'),
      {
        ...opts,
        headers: { ...opts.headers, 'If-Match': plan.etag },
      },
    );
  } catch (e) {
    if (
      dry &&
      e instanceof api.ApiError &&
      [412, 422, 507].includes(e.status) &&
      isPreview(e.body)
    ) {
      // A refused response can show the proposed diff but can never authorize apply.
      return { ...e.body, wouldCommit: false };
    }
    throw e;
  }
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
  fromBranch: string;
  toBranch: string;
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
