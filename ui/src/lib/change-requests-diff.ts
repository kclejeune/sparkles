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

/** Characters forbidden inside an N-Triples IRIREF (`<...>`), which also excludes RDF 1.2 triple terms `<<( ... )>>`. */
const INVALID_IRI_CHARS = /[\u0000-\u0020<>"{}|^`]/;

/**
 * Extract a single IRI from an N-Triples IRI token `<...>`, or null for blank nodes,
 * literals, malformed tokens and RDF 1.2 triple terms (`<<( ... )>>`).
 */
export function parseNtIri(nt: string): string | null {
  const s = nt.trim();
  if (s.length < 3 || !s.startsWith('<') || !s.endsWith('>') || s.startsWith('<<')) return null;
  const inner = s.slice(1, -1);
  if (!inner || inner.startsWith('_:') || INVALID_IRI_CHARS.test(inner)) return null;
  return inner;
}

/**
 * Normalize a graph value from server diff JSON (`null`, `<urn:...>`, bare `urn:...`,
 * or blank-node graph `_:...` / `<_:...>`): unwraps angle brackets on named-graph IRIs
 * while preserving `null` (default graph) and blank-node identifiers verbatim.
 */
export function normalizeDiffGraph(graph: string | null | undefined): string | null {
  if (graph == null) return null;
  const trimmed = graph.trim();
  if (!trimmed) return null;
  const iri = parseNtIri(trimmed);
  if (iri) return iri;
  if (trimmed.startsWith('<_:') && trimmed.endsWith('>')) return trimmed.slice(1, -1);
  return trimmed;
}

/** Whether a normalized graph identifier is a named-graph IRI (not default `null` or a blank node). */
export function isNamedGraphIri(graph: string | null): graph is string {
  return graph != null && graph.length > 0 && !graph.startsWith('_:');
}

/** Whether `iri` belongs to a standard RDF/RDFS/OWL/XSD/SKOS/SHACL meta-vocabulary. */
export function isMetaVocabularyIri(iri: string): boolean {
  return META_NAMESPACES.some((ns) => iri.startsWith(ns));
}

export type ChangedEntity = {
  iri: string;
  added: number;
  removed: number;
  /** A graph on the same side as the revision chosen for the link. */
  linkGraph: string | null;
  /** Distinct normalized graphs in which quads touching this entity changed (`null` means default graph). */
  graphs: (string | null)[];
};

export type GraphDiffSummary = {
  graph: string | null;
  added: number;
  removed: number;
};

/**
 * Compute the `GET /{ds}/diff` parameters for a change request, or `null` when neither
 * the live branches nor a recorded merge commit can be read. Historical merged requests
 * without a recorded merge commit return `null` instead of falling through to live heads.
 */
export function diffQueryForRequest(
  req: ChangeRequest,
  limit = CHANGE_REQUEST_DIFF_LIMIT,
): (DiffOptions & { mode: 'branch' | 'mergedCommit'; editorBranch: string | null }) | null {
  if (req.unreadable) return null;
  if (req.status === 'merged') {
    if (req.mergedCommit != null && req.mergedCommit > 0 && req.target) {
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
    return null;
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

/** Filter diff quads by normalized graph selection and optional case-insensitive substring query. */
export function filterDiffQuads(
  quads: readonly DiffQuad[],
  opts: { graph?: string | null | 'all'; graphs?: readonly string[] | null; query?: string } = {},
): DiffQuad[] {
  const q = opts.query?.trim().toLowerCase() ?? '';
  const allowedGraphs =
    opts.graphs && opts.graphs.length > 0
      ? new Set<string | null>(opts.graphs.map((g) => normalizeDiffGraph(g)))
      : null;
  const targetGraph =
    opts.graph === undefined || opts.graph === 'all' ? opts.graph : normalizeDiffGraph(opts.graph);
  return quads.filter((row) => {
    const rowGraph = normalizeDiffGraph(row.graph);
    if (allowedGraphs && !allowedGraphs.has(rowGraph)) return false;
    if (targetGraph !== undefined && targetGraph !== 'all') {
      if (rowGraph !== targetGraph) return false;
    }
    if (q) {
      const base = `${row.subject} ${row.predicate} ${row.object}`;
      const normHay = `${base} ${rowGraph ?? 'default'}`.toLowerCase();
      const rawHay = row.graph ? `${base} ${row.graph}`.toLowerCase() : normHay;
      if (!normHay.includes(q) && !rawHay.includes(q)) return false;
    }
    return true;
  });
}

/** Summarise added and removed quad counts by normalized graph, default graph first. */
export function summarizeDiffGraphs(quads: readonly DiffQuad[]): GraphDiffSummary[] {
  const byGraph = new Map<string, GraphDiffSummary>();
  for (const q of quads) {
    const norm = normalizeDiffGraph(q.graph);
    const key = norm ?? '';
    let entry = byGraph.get(key);
    if (!entry) {
      entry = { graph: norm, added: 0, removed: 0 };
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
 * included when they are not already counted on the same quad. Blank nodes and RDF 1.2
 * triple terms are skipped.
 */
export function extractChangedEntities(
  quads: readonly DiffQuad[],
  opts: { graphs?: readonly string[] | null } = {},
): ChangedEntity[] {
  const filtered =
    opts.graphs && opts.graphs.length > 0 ? filterDiffQuads(quads, { graphs: opts.graphs }) : quads;
  const map = new Map<
    string,
    { added: number; removed: number; linkGraph: string | null; graphs: Set<string | null> }
  >();

  const touch = (iri: string, op: '+' | '-', graph: string | null) => {
    let entry = map.get(iri);
    if (!entry) {
      entry = { added: 0, removed: 0, linkGraph: null, graphs: new Set() };
      map.set(iri, entry);
    }
    // Once an addition exists, links use the after side, even for moves to default.
    if (op === '+') {
      if (!entry.added) entry.linkGraph = null;
      entry.added++;
    } else entry.removed++;
    if ((op === '+' || !entry.added) && isNamedGraphIri(graph)) entry.linkGraph ??= graph;
    entry.graphs.add(graph);
  };

  for (const q of filtered) {
    const normGraph = normalizeDiffGraph(q.graph);
    const touched = new Set<string>();
    const subj = parseNtIri(q.subject);
    if (subj) {
      touched.add(subj);
      touch(subj, q.op, normGraph);
    }
    const obj = parseNtIri(q.object);
    if (obj && !isMetaVocabularyIri(obj) && !touched.has(obj)) {
      touched.add(obj);
      touch(obj, q.op, normGraph);
    }
  }

  return [...map.entries()]
    .map(([iri, info]) => ({
      iri,
      added: info.added,
      removed: info.removed,
      linkGraph: info.linkGraph,
      graphs: [...info.graphs].sort((a, b) =>
        a === null ? -1 : b === null ? 1 : a.localeCompare(b),
      ),
    }))
    .sort((a, b) => {
      const diff = b.added + b.removed - (a.added + a.removed);
      return diff !== 0 ? diff : a.iri.localeCompare(b.iri);
    });
}

export function revisionPair(d: import('./api').Diff) {
  return { from: 'commit:' + d.from.commit.seq, to: 'commit:' + d.to.commit.seq };
}

/** A changed subject may only exist before removal. */
export function entityRevision(
  request: ChangeRequest,
  d: import('./api').Diff,
  entity: Pick<ChangedEntity, 'added' | 'linkGraph'>,
) {
  const before = entity.added === 0;
  const branch = before || request.status === 'merged' ? request.target : request.source;
  return {
    branch,
    graph: entity.linkGraph,
    at: before ? revisionPair(d).from : revisionPair(d).to,
  };
}

export function sameReview(a: import('./api').Diff, b: import('./api').Diff) {
  return (
    a.datasetId === b.datasetId &&
    a.from.commit.seq === b.from.commit.seq &&
    a.to.commit.seq === b.to.commit.seq &&
    a.added === b.added &&
    a.removed === b.removed
  );
}
