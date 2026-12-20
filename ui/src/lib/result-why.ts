import type { PlanNode, Reasoning, Term } from './api';
import { parseTermText } from './forms';
import type { WhyContext, WhyTriple } from './why';

/** Derive operators name an RDF triple followed by the binding adornment.
 * Path steps, DESCRIBE probes and unprojected terms have no row-local proof target. */
export function rowExplanations(plan: PlanNode | undefined, vars: string[]) {
  const patterns: (Term | number)[][] = [];
  const visit = (node: PlanNode) => {
    if (node.operator === 'Derive') {
      const match = /^(\?\S+|<[^>]+>) (\?\S+|<[^>]+>) (.+) as \S+/.exec(node.description);
      if (match) {
        const positions = match.slice(1).map((token) => {
          if (token.startsWith('?')) return vars.indexOf(token.slice(1));
          const term = parseTermText(token, {});
          return 'error' in term ? -1 : term;
        });
        if (!positions.includes(-1)) patterns.push(positions);
      }
    }
    node.children?.forEach(visit);
  };
  if (plan) visit(plan);
  if (!patterns.length) return;
  return (row: (Term | null)[]): WhyTriple[] =>
    patterns.flatMap((parts) => {
      const [s, p, o] = parts.map((x) => (typeof x === 'number' ? row[x] : x));
      return s?.type === 'uri' && p?.type === 'uri' && (o?.type === 'literal' || o?.type === 'uri')
        ? [{ s, p, o }]
        : [];
    });
}

// A Derive row comes from demand evaluation even when auto selected it.
// Use the completed read's settings, since the controls may have changed since then.
export function rowWhyContext(reasoning?: Reasoning | null, profile?: string): WhyContext {
  return reasoning === 'materialized' || reasoning === true
    ? { source: 'materialized' }
    : { source: 'demand', profile };
}
