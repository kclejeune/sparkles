import type { Hierarchy } from '$lib/browse';

// Keep selected rows separate from regular pages. Including them in the level's
// offset would skip siblings when the user requests the next page.
export function selectionPath(answer: Hierarchy, iri: string) {
  const path = new Map<string, string[]>();
  const nodes = new Set([iri, ...(answer.ancestors?.nodes.map((n) => n.iri) ?? [])]);
  const children = new Set<string>();
  for (const [child, parent] of answer.ancestors?.edges ?? []) {
    if (!nodes.has(child) || !nodes.has(parent)) continue;
    children.add(child);
    const level = path.get(parent) ?? [];
    level.push(child);
    path.set(parent, level);
  }
  for (const node of nodes)
    if (!children.has(node)) {
      const roots = path.get('') ?? [];
      roots.push(node);
      path.set('', roots);
    }
  return path;
}
export function withSelection(rows: string[], extra?: string[]) {
  return extra?.length ? [...new Set([...rows, ...extra])] : rows;
}
