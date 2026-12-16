import { expect, it } from 'vitest';
import { sameInputs, filterFindings, findingText, rejectionText } from './validation-queue';
import type { ShaclResult, ValidationCheck } from './api';

it('binds a report to its target, text, map, graph, syntax, inference and association settings', () => {
  const run = {
    target: 'org',
    shapes: 'one',
    map: 'm',
    options: {
      graph: 'default',
      syntax: 'turtle' as const,
      reasoning: true,
      onlyNonconformant: true,
    },
  };
  expect(sameInputs(run, { ...run })).toBe(true);
  for (const changed of [
    { target: 'org@draft' },
    { shapes: 'two' },
    { map: 'n' },
    ...[
      { graph: 'union' },
      { syntax: 'shaclc' as const },
      { reasoning: false },
      { onlyNonconformant: false },
    ].map((option) => ({ options: { ...run.options, ...option } })),
  ]) {
    expect(sameInputs(run, { ...run, ...changed })).toBe(false);
  }
});

it('searches shape and policy findings without changing the original queue', () => {
  const uri = (value: string) => ({ type: 'uri' as const, value });
  const finding: ShaclResult = {
    focusNode: uri('urn:Person'),
    value: null,
    resultPath: null,
    sourceShape: uri('urn:name'),
    severity: uri('urn:warning'),
    messages: ['Missing label'],
    sourceConstraintComponent: uri('urn:required'),
  };
  const rows = [finding, { ...finding, focusNode: uri('urn:Other') }];
  expect(filterFindings(rows, findingText, ' PERSON ')).toEqual([finding]);
  expect(filterFindings(rows, findingText, 'missing')).toHaveLength(2);
  expect(filterFindings(rows, findingText, '')).toBe(rows);
  expect(rejectionText({ first: finding, kind: 'update' } as unknown as ValidationCheck)).toContain(
    'urn:Person',
  );
});
