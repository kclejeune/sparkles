// Shared helpers for the Workbench editors (ontology and thesaurus).
import * as api from './api';
import { usedQuery, validIri } from './ontology';

/**
 * Validate a target IRI for an in-graph rename: syntax, non-identity and unused check.
 * Returns the trimmed target IRI on success, or a user-facing error message.
 */
export async function validateRenameIri(
  target: string,
  graph: string | null,
  from: string,
  rawTo: string,
): Promise<{ ok: true; to: string } | { ok: false; error: string }> {
  const to = rawTo.trim();
  if (!validIri(to)) return { ok: false, error: 'The new IRI is not an absolute IRI.' };
  if (to === from) return { ok: false, error: 'The new IRI is the same as the old one.' };
  try {
    const used = await api.query(target, usedQuery(to, graph), { nocache: true });
    if (used.boolean) return { ok: false, error: 'The graph already uses the new IRI.' };
  } catch (e) {
    return { ok: false, error: api.errorMessage(e) };
  }
  return { ok: true, to };
}
