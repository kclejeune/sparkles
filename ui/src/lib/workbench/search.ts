import { json } from '$lib/api';
import type { EntitySearch, searchEntities as shellSearch } from '$lib/entity-search';
import { iriForm } from '$lib/iri-form.svelte';

type SearchOptions = Omit<NonNullable<Parameters<typeof shellSearch>[2]>, 'graph'> & {
  graph?: string | null | string[];
  at?: string | null;
  inferences?: boolean;
};
export type SearchPage = EntitySearch & {
  commit: number;
  inferences?: { included: boolean; stale?: boolean | null };
};
export function inferenceNotice(page: SearchPage) {
  const info = page.inferences;
  if (!info?.included) return 'No materialized inferences were included.';
  if (info.stale) return 'Search includes stale materialized inferences.';
  return info.stale === false
    ? 'Search includes materialized inferences.'
    : 'Inference freshness is unknown.';
}
export async function searchEntities(target: string, q: string, options: SearchOptions = {}) {
  const p = new URLSearchParams({ q, limit: String(options.limit ?? 10) });
  const lang = options.lang ?? iriForm.languages;
  if (lang.length) p.set('lang', lang.join(','));
  if (options.kind?.length) p.set('kind', options.kind.join(','));
  if (Array.isArray(options.graph)) {
    for (const graph of options.graph) p.append('graph', graph);
  } else if (options.graph !== undefined) p.set('graph', options.graph ?? 'default');
  if (options.imports === false) p.set('imports', 'false');
  if (options.offset) p.set('offset', String(options.offset));
  if (options.at) p.set('at', options.at);
  if (options.inferences) p.set('inferences', 'true');
  const page = await json<SearchPage>(
    `/api/v1/datasets/${encodeURIComponent(target)}/ontology/search?${p}`,
    {
      signal: options.signal,
    },
  );
  const pin = options.at?.match(/^(?:commit:)?(\d+)$/);
  if (pin && page.commit !== Number(pin[1]))
    throw new Error('Search returned a different revision.');
  return page;
}
