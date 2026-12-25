import { expect, it } from 'vitest';
import { ApiError } from './api';
import { gateFailure, gateOfPreview, overrideRequest } from './merge-gate';
it('binds every blocking check to both branch incarnations and heads', () => {
  const gate = {
    passed: false,
    source: { branch: 'dev', seq: 1, branchId: 'a' },
    target: { branch: 'main', seq: 2, branchId: 'b' },
    suites: [{ suite: 'urn:s', passed: false, blocked: ['urn:a', 'urn:b'] }],
  };
  const heads = { source: 1, target: 2 };
  expect(overrideRequest(gate, ' exception ', 'dev', 'main', heads)).toEqual({
    expect: { ...heads, sourceId: 'a', targetId: 'b' },
    gateOverride: { reason: 'exception', checks: ['urn:a', 'urn:b'] },
  });
  expect(
    overrideRequest(gate, 'exception', 'dev', 'main', { ...heads, target: 3 }),
  ).toBeUndefined();
  expect(
    overrideRequest(
      { ...gate, suites: [{ ...gate.suites[0], error: 'timeout' }] },
      'reason',
      'dev',
      'main',
      heads,
    ),
  ).toBeUndefined();
  expect(gateFailure(new ApiError(422, 'rejected', { body: { validation: {} } }))).toBeUndefined();
  expect(
    gateFailure(new ApiError(422, 'refused', { code: 'gate-failed', body: { gate } })),
  ).toEqual(gate);
});
it('tells an overridden refusal from a verdict that stands', () => {
  const refusal = {
    passed: false,
    source: { branch: 'dev', seq: 1, branchId: 'a' },
    target: { branch: 'main', seq: 2, branchId: 'b' },
    suites: [{ suite: 'urn:s', passed: false, blocked: ['urn:a'] }],
  };
  const passed = { ...refusal, passed: true, suites: [] };
  const admitted = {
    ...refusal,
    overridden: { principal: 'user:admin', reason: 'known', checks: ['urn:a'] },
  };
  // the server keeps `passed: false` on a verdict that an override admits
  expect(gateOfPreview({ merge: { gate: admitted } }, refusal, null)).toEqual({
    gate: null,
    overridden: admitted,
  });
  expect(gateOfPreview({ merge: { gate: passed } }, null, null).gate).toBe(passed);
  // the checks pass now, so nothing is overridden
  expect(gateOfPreview({ merge: { gate: passed } }, refusal, null)).toEqual({
    gate: passed,
    overridden: null,
  });
  expect(gateOfPreview(null, refusal, null)).toEqual({ gate: refusal, overridden: null });
  expect(gateOfPreview({ merge: {} }, refusal, null)).toEqual({ gate: null, overridden: refusal });
  expect(gateOfPreview(null, null, null)).toEqual({ gate: null, overridden: null });
});
