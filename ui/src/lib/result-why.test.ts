import { expect, it } from 'vitest';
import { rowExplanations } from './result-why';
import type { PlanNode } from './api';
it('grounds only intensional triples with projected, bound terms, including literal constants', () => {
  const empty: PlanNode = {
    operator: 'Reason',
    description: '',
    columns: [],
    sortedOn: [],
    estimatedRows: 0,
    estimatedCost: 0,
    actualRows: 0,
    timeMs: 0,
    cached: false,
    children: [],
  };
  const derive = (description: string) => ({ ...empty, operator: 'Derive', description });
  const plan = {
    ...empty,
    children: [
      derive('?s <urn:p> ?o as bff'),
      derive('?s ?p "Alice as A"@en as bfb'),
      derive('property path step as fff'),
      derive('?s <urn:p> ?hidden as fff'),
    ],
  };
  const why = rowExplanations(plan, ['p', 's', 'o'])!;
  const s = { type: 'uri' as const, value: 'urn:s' },
    p = { type: 'uri' as const, value: 'urn:p' };
  expect(why([p, s, null])).toEqual([
    { s, p, o: { type: 'literal', value: 'Alice as A', 'xml:lang': 'en' } },
  ]);
  expect(why([p, null, p])).toEqual([]);
  expect(why([p, s, p])).toHaveLength(2);
});
