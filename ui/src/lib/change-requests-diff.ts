// Pure helpers for the inline diff of a vocabulary change request (ROADMAP item 1659,
// docs/specs/U12-ontology-workbench/SPEC.md#vocabulary-governance): extracts changed entities
// from branch diff quads, groups counts by graph and filters quads without Svelte state.
import type { DiffOptions, DiffQuad } from './api';
import type { ChangeRequest } from './change-requests';
import { WELL_KNOWN } from './rdf';

/** Maximum changed quads fetched inline in the change-request review pane. */
export const CHANGE_REQUEST_DIFF_LIMIT = 200;

/** Built-in schema namespaces excluded from the changed-entities summary when only referenced as types or predicates. */
const META_NAMESPACES = [
  WELL_KNOWN.rdf,
  WELL_KNOWN.rdfs,
  WELL_KNOWN.owl,
  WELL_KNOWN.xsd,
  WELL_KNOWN.skos,
  WELL_KNOWN.sh,
];

/** Extract an IRI from an N-Triples IRI token `<...>`, or null for blank nodes and literals. */
export function parseNtIri(nt: string): string | null {
  const s = nt.trim();
  if (s.length < 3 || !s.startsWith('<') || !s.endsWith('>')) return null;
  const inner = s.slice(1, -1);
  return inner.length > 0 && !inner.startsWith('_:') ? inner : null;
}

/** Whether `iri` belongs to a standard RDF/RDFS/OWL/XSD/SKOS/SHACL meta-vocabulary. */
export function isMetaVocabularyIri(iri: string): boolean {
  return META_NAMESPACES.some((ns) => iri.startsWith(ns));
}

export type ChangedEntity = {
  iri: string;
  added: number;
  removed: number;
  /** Distinct graphs in which quads touching this entity changed (`null` means default graph). */
  graphs: (string | null)[];
};

export type GraphDiffSummary = {
  graph: string | null;
  added: number;
  removed: number;
};

/**
 * Compute the `GET /{ds}/diff` parameters for a change request, or `null` when neither
 * the live branches nor a recorded merge commit can be read.
 */
export function diffQueryForRequest(
  req: ChangeRequest,
  limit = CHANGE_REQUEST_DIFF_LIMIT,
): (DiffOptions & { mode: 'branch' | 'mergedCommit'; editorBranch: string | null }) | null {
  if (req.unreadable) return null;
  if (req.status === 'merged' && req.mergedCommit != null && req.mergedCommit > 0 && req.target) {
    return {
      mode: 'mergedCommit',
      editorBranch: req.target,
      fromBranch: req.target,
      toBranch: req.target,
      from: `commit:${req.mergedCommit - 1}`,
      to: `commit:${req.mergedCommit}`,
      quads: true,
      limit,
    };
  }
  if (!req.target || req.sourceGone) return null;
  return {
    mode: 'branch',
    editorBranch: req.source,
    fromBranch: req.target,
    toBranch: req.source,
    from: 'head',
    to: req.sourceHead != null ? `commit:${req.sourceHead}` : 'head',
    quads: true,
    limit,
  };
}

/** Filter diff quads by graph selection and optional case-insensitive substring query. */
export function filterDiffQuads(
  quads: readonly DiffQuad[],
  opts: { graph?: string | null | 'all'; graphs?: readonly string[] | null; query?: string } = {},
): DiffQuad[] {
  const q = opts.query?.trim().toLowerCase() ?? '';
  const allowedGraphs =
    opts.graphs && opts.graphs.length > 0 ? new Set<string | null>(opts.graphs) : null;
  return quads.filter((row) => {
    if (allowedGraphs && !allowedGraphs.has(row.graph)) return false;
    if (opts.graph !== undefined && opts.graph !== 'all') {
      if (row.graph !== opts.graph) return false;
    }
    if (q) {
      const hay =
        `${row.subject} ${row.predicate} ${row.object} ${row.graph ?? 'default'}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });
}

/** Summarise added and removed quad counts by graph, default graph first. */
export function summarizeDiffGraphs(quads: readonly DiffQuad[]): GraphDiffSummary[] {
  const byGraph = new Map<string, GraphDiffSummary>();
  for (const q of quads) {
    const key = q.graph ?? '';
    let entry = byGraph.get(key);
    if (!entry) {
      entry = { graph: q.graph, added: 0, removed: 0 };
      byGraph.set(key, entry);
    }
    if (q.op === '+') entry.added++;
    else entry.removed++;
  }
  return [...byGraph.values()].sort((a, b) => {
    if (a.graph === null) return -1;
    if (b.graph === null) return 1;
    return a.graph.localeCompare(b.graph);
  });
}

/**
 * Extract the named entities changed by `quads`, sorted by total quad changes descending
 * and then lexically by IRI. Subjects are always included; non-meta object IRIs are also
 * included when they are not already counted on the same quad.
 */
export function extractChangedEntities(
  quads: readonly DiffQuad[],
  opts: { graphs?: readonly string[] | null } = {},
): ChangedEntity[] {
  const filtered =
    opts.graphs && opts.graphs.length > 0 ? filterDiffQuads(quads, { graphs: opts.graphs }) : quads;
  const map = new Map<string, { added: number; removed: number; graphs: Set<string | null> }>();

  const touch = (iri: string, op: '+' | '-', graph: string | null) => {
    let entry = map.get(iri);
    if (!entry) {
      entry = { added: 0, removed: 0, graphs: new Set() };
      map.set(iri, entry);
    }
    if (op === '+') entry.added++;
    else entry.removed++;
    entry.graphs.add(graph);
  };

  for (const q of filtered) {
    const touched = new Set<string>();
    const subj = parseNtIri(q.subject);
    if (subj) {
      touched.add(subj);
      touch(subj, q.op, q.graph);
    }
    const obj = parseNtIri(q.object);
    if (obj && !isMetaVocabularyIri(obj) && !touched.has(obj)) {
      touched.add(obj);
      touch(obj, q.op, q.graph);
    }
  }

  return [...map.entries()]
    .map(([iri, info]) => ({
      iri,
      added: info.added,
      removed: info.removed,
      graphs: [...info.graphs].sort((a, b) =>
        a === null ? -1 : b === null ? 1 : a.localeCompare(b),
      ),
    }))
    .sort((a, b) => {
      const diff = b.added + b.removed - (a.added + a.removed);
      return diff !== 0 ? diff : a.iri.localeCompare(b.iri);
    });
}
