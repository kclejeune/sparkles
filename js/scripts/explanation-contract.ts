import type { components, operations, paths } from '../client/src/openapi.js';

// Compile the generated explanation contract as a normal API consumer does.
export function explanationDetails(answer: components['schemas']['Explanation']) {
  const missing = answer.hypotheses?.flatMap((hypothesis) =>
    hypothesis.missing.map((triple) => triple.s.value),
  );
  const blockers = answer.rules?.flatMap((candidate) =>
    candidate.blockedBy?.map((blocker) => blocker.call),
  );
  const reads = answer.trees?.map((tree) => tree.read?.source);
  return { missing, blockers, reads };
}

// These values remain typed through generated tuples, supports and preview reports.
export function entailmentDetails(
  diff: components['schemas']['EntailmentDiff'],
  supports: components['schemas']['JustificationReport'],
  preview: components['schemas']['DryRunReport'],
  request: components['schemas']['InferenceExplainRequest'],
) {
  const subjects = diff.sample.added.map(([subject]) => subject.type);
  const roles = supports.results.flatMap((result) =>
    result.justifications.flatMap((support) => support.facts.map((fact) => fact.role)),
  );
  return { subjects, roles, changes: preview.entailments?.added, triple: request.triple };
}

// Interned empty parameter objects preserve the exact structural type, required params,
// and forbidden param rejections.
type AssertExact<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : never;

type ExpectedEmptyParams = {
  query?: never;
  header?: never;
  path?: never;
  cookie?: never;
};

export const exactPathEmptyParams: AssertExact<
  paths['/api/v1/server/live']['parameters'],
  ExpectedEmptyParams
> = true;
export const exactOpEmptyParams: AssertExact<
  operations['nativePing']['parameters'],
  ExpectedEmptyParams
> = true;

export function parameterContracts() {
  const validEmptyOp: operations['nativePing']['parameters'] = {};
  const validEmptyPath: paths['/api/v1/server/live']['parameters'] = {};
  // @ts-expect-error query parameters are forbidden on parameterless operations
  const forbiddenQuery: operations['nativePing']['parameters'] = { query: { extra: 'x' } };
  // @ts-expect-error path parameters are forbidden on parameterless path items
  const forbiddenPath: paths['/api/v1/server/live']['parameters'] = { path: { ds: 'x' } };

  const validRequired: operations['nativeGetDataset']['parameters'] = {
    path: { ds: 'default' },
  };
  // @ts-expect-error path.ds is required on nativeGetDataset
  const missingRequired: operations['nativeGetDataset']['parameters'] = {};
  const forbiddenExtra: operations['nativeGetDataset']['parameters'] = {
    path: { ds: 'default' },
    // @ts-expect-error query parameters are forbidden on nativeGetDataset
    query: { extra: 'x' },
  };

  return {
    validEmptyOp,
    validEmptyPath,
    forbiddenQuery,
    forbiddenPath,
    validRequired,
    missingRequired,
    forbiddenExtra,
  };
}
