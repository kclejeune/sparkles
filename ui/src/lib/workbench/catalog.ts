import { json } from '$lib/api';
import { splitTarget } from '$lib/branches';
import { loadPolicy, validIri } from '$lib/ontology';

type Policy = {
  resource: string;
  policy: { namespace: string; rule: { kind: 'slug' | 'uuid' | 'ulid' | 'sequence' | 'obo' } };
};
export function localPolicy(name: string, iri: string | null) {
  const p = loadPolicy(name, iri);
  if (p.mode === 'sequence') p.mode = 'label';
  return p;
}
export async function discover(target: string, graph: string | null, signal: AbortSignal) {
  const p = new URLSearchParams({ graph: graph ?? 'default' });
  const data = await json<{ policies: Policy[] }>(
    `/api/v1/datasets/${encodeURIComponent(target)}/ontology/iri-policy?${p}`,
    { signal, cache: 'no-store' },
  );
  return data.policies;
}
export async function reserve(target: string, policy: Policy, label: string) {
  const { name } = splitTarget(target);
  const answer = await json<{ iri: string }>(
    `/api/v1/datasets/${encodeURIComponent(name)}/catalog/resources/${encodeURIComponent(policy.resource)}/mint`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(policy.policy.rule.kind === 'slug' ? { label: label.trim() } : {}),
    },
  );
  if (!validIri(answer.iri)) throw new Error('The reservation returned no absolute IRI.');
  return answer.iri;
}
