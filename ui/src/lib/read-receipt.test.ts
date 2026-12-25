import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { ApiError } from './api';
import {
  answeredRead,
  COMPLETION_STATUSES,
  EVIDENCE_SOURCES,
  failedRead,
  parseReadReceipt,
  readScope,
  REASONING_FRESHNESS,
  receiptFacts,
  receiptFileName,
  ReceiptVersionError,
  stateReason,
  type ReadReceiptV1,
} from './read-receipt';

const here = dirname(fileURLToPath(import.meta.url));
const read = (path: string) => JSON.parse(readFileSync(resolve(here, '../../..', path), 'utf8'));
type Case = { name: string; receipt: unknown };
const fixtures: { accepted: Case[]; refused: Case[] } = read('testsuite/read-receipt/v1.json');

const receipt = (over: Partial<ReadReceiptV1> = {}): ReadReceiptV1 => ({
  version: 1,
  dataset: 'uni',
  branch: 'main',
  commit: 42,
  evidenceSource: 'asserted',
  effectiveReasoning: { profile: 'none', freshness: 'notApplicable' },
  completionStatus: 'complete',
  caps: {},
  ...over,
});
const inferred = (freshness: 'fresh' | 'stale' | 'unknown') =>
  receipt({ evidenceSource: 'materialized', effectiveReasoning: { profile: 'rdfs', freshness } });

describe('the shared contract', () => {
  it.each(fixtures.accepted)('accepts $name', (c) => {
    expect(parseReadReceipt(c.receipt)).toEqual(c.receipt);
  });

  it.each(fixtures.refused)('refuses $name', (c) => {
    expect(() => parseReadReceipt(c.receipt)).toThrow();
  });

  it('names the values of the OpenAPI description', () => {
    const { ReadReceiptV1: r, EffectiveReasoning: e } =
      read('docs/openapi.json').components.schemas;
    expect(r.properties.completionStatus.enum).toEqual(COMPLETION_STATUSES);
    expect(r.properties.evidenceSource.examples).toEqual(EVIDENCE_SOURCES);
    expect(e.properties.freshness.enum).toEqual(REASONING_FRESHNESS);
  });

  it('ignores a member of a later release', () => {
    expect(answeredRead({ ...receipt(), added: 1 }, readScope('uni')).state).toBe('ready');
  });

  it('tells another version from a malformed receipt', () => {
    expect(() => parseReadReceipt({ version: 2 })).toThrow(ReceiptVersionError);
    expect(answeredRead({ version: 2 }, readScope('uni')).state).toBe('unsupported');
    expect(answeredRead({ version: 1 }, readScope('uni')).state).toBe('unavailable');
    expect(answeredRead(null, readScope('uni')).state).toBe('unavailable');
  });
});

describe('answeredRead', () => {
  const state = (r: ReadReceiptV1, target = 'uni', at: number | null = null, head?: number) =>
    answeredRead(r, readScope(target, at), head).state;

  it('is ready when the answer is whole and current', () => {
    expect(state(receipt())).toBe('ready');
    expect(state(inferred('fresh'), 'uni', null, 42)).toBe('ready');
  });

  it('is stale when the inferences are not known to be current', () => {
    expect(state(inferred('stale'))).toBe('stale');
    expect(state(inferred('unknown'))).toBe('stale');
  });

  it('is stale behind the head only when the scope follows it', () => {
    expect(state(receipt(), 'uni', null, 43)).toBe('stale');
    expect(state(receipt(), 'uni', 42, 43)).toBe('ready');
  });

  it.each(['truncated', 'partial', 'timedOut'] as const)('is incomplete when %s', (s) => {
    expect(state(receipt({ completionStatus: s }))).toBe('incomplete');
    expect(state({ ...inferred('stale'), completionStatus: s })).toBe('incomplete');
  });

  it('refuses the answer of another scope', () => {
    expect(state(receipt(), 'other')).toBe('unavailable');
    expect(state(receipt(), 'uni@dev')).toBe('unavailable');
    expect(state(receipt(), 'uni', 41)).toBe('unavailable');
    expect(state(receipt({ branch: 'dev' }), 'uni@dev')).toBe('ready');
  });

  it('refuses a receipt of another commit than the answer names', () => {
    const answered = (commit?: number | null, head: number | null = null) =>
      answeredRead(receipt(), readScope('uni'), head, { commit });
    expect(answered(42).state).toBe('ready');
    // an answer without a commit contradicts nothing
    expect(answered().state).toBe('ready');
    expect(answered(null).state).toBe('ready');
    // the commit is checked apart from the head, which only makes an answer stale
    expect(answered(42, 43).state).toBe('stale');
    for (const head of [null, 42, 43])
      expect(answered(43, head)).toEqual({
        state: 'unavailable',
        reason: 'The receipt names commit 42, but the answer was read at commit 43.',
      });
  });

  it('refuses the receipt of an answer whose identity conflicts', () => {
    const answered = (conflict?: boolean) =>
      answeredRead(receipt(), readScope('uni'), null, { commit: 42, conflict });
    expect(answered(false).state).toBe('ready');
    expect(answered(true)).toEqual({
      state: 'unavailable',
      reason: 'The server sent conflicting information about what it read.',
    });
  });

  it.each(['datasetId', 'branchId'] as const)('refuses a contradictory %s', (key) => {
    const [a, b] = ['3f1c9a2e-7b4d-4c1e-9a55-0c2b8e61d7aa', '8a0f2d14-51c6-4c0b-8f0e-2f6f0f9b7c31'];
    const scope = readScope('uni', null, { [key]: a });
    expect(answeredRead(receipt({ [key]: a }), scope).state).toBe('ready');
    expect(answeredRead(receipt({ [key]: b }), scope).state).toBe('unavailable');
    expect(answeredRead(receipt(), scope).state).toBe('ready');
    expect(answeredRead(receipt({ [key]: b }), readScope('uni')).state).toBe('ready');
  });
});

describe('failedRead', () => {
  it.each([
    [401, 'unauthorized'],
    [403, 'unauthorized'],
    [405, 'unsupported'],
    [406, 'unsupported'],
    [501, 'unsupported'],
    [404, 'unavailable'],
    [408, 'unavailable'],
    [410, 'unavailable'],
    [503, 'unavailable'],
    [507, 'unavailable'],
  ])('maps %i to %s', (status, state) => {
    expect(failedRead(new ApiError(status, 'why'))).toEqual({ state, reason: 'why' });
  });

  it('has no outcome for a cancelled read', () => {
    expect(failedRead(new DOMException('Aborted', 'AbortError'))).toBeNull();
    const reason = AbortSignal.abort().reason;
    expect(failedRead(reason)).toBeNull();
    // a deadline is a failure and not a cancellation
    expect(failedRead(new DOMException('Too slow', 'TimeoutError'))?.state).toBe('unavailable');
  });

  it('is unavailable when the server could not be reached', () => {
    expect(failedRead(new TypeError('Failed to fetch'))).toEqual({
      state: 'unavailable',
      reason: 'Failed to fetch',
    });
  });
});

describe('the inspector', () => {
  const facts = (r: ReadReceiptV1) =>
    Object.fromEntries(receiptFacts(r).map((f) => [f.label, f.value]));

  it('describes the receipt in words', () => {
    expect(facts(receipt({ datasetId: 'id-1', commit: 1042 }))).toEqual({
      Dataset: 'uni (id-1)',
      Branch: 'main',
      Commit: '1,042',
      Evidence: 'Asserted facts',
      Reasoning: 'None',
      Completion: 'Whole answer',
      Limits: 'None',
    });
    const stale = receipt({
      evidenceSource: 'materialized',
      effectiveReasoning: { profile: 'rdfs', freshness: 'stale', commitsSince: 1 },
      completionStatus: 'truncated',
      caps: { rows: 0, bytes: 1024, timeMs: 30_000 },
    });
    expect(facts(stale)).toMatchObject({
      Reasoning: 'rdfs, stale by 1 commit',
      Completion: 'Cut at a limit',
      Limits: '0 rows, 1.0 KiB, 30.0 s',
    });
    // a restricted caller's receipt leaves the count out
    expect(facts(inferred('stale')).Reasoning).toBe('rdfs, stale');
  });

  it('shows an evidence source of a later release as given', () => {
    expect(facts(receipt({ evidenceSource: 'sensor' })).Evidence).toBe('sensor');
  });

  it('gives the reason for each answered state', () => {
    expect(stateReason('ready', receipt())).toContain('whole and current');
    expect(stateReason('stale', receipt())).toBe('The branch has changed since commit 42.');
    expect(stateReason('stale', inferred('stale'))).toContain('older than the commit');
    expect(stateReason('stale', inferred('unknown'))).toContain('not known');
    const partial = receipt({ completionStatus: 'partial' });
    expect(stateReason('incomplete', partial)).toContain('SERVICE SILENT');
  });

  it('names the file after the read', () => {
    expect(receiptFileName(receipt({ branch: 'feat/x' }))).toBe('read-receipt-uni-feat_x-42.json');
  });
});
