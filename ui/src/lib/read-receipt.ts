// The read receipt and read state shared by every page (spec C35). The receipt mirrors
// `ReadReceiptV1` in docs/openapi.json and `sparkles_core::read_receipt`.
import { ApiError } from './api';
import { splitTarget } from './branches';

export const READ_RECEIPT_VERSION = 1;
export const EVIDENCE_SOURCES = [
  'asserted',
  'materialized',
  'derived',
  'mixed',
  'classification',
  'external',
] as const;
export const REASONING_FRESHNESS = ['fresh', 'stale', 'unknown', 'notApplicable'] as const;
export const COMPLETION_STATUSES = ['complete', 'truncated', 'partial', 'timedOut'] as const;

/** The set is open. A page shows a value it does not know as given. */
export type EvidenceSource = (typeof EVIDENCE_SOURCES)[number] | (string & {});
export type ReasoningFreshness = (typeof REASONING_FRESHNESS)[number];
export type CompletionStatus = (typeof COMPLETION_STATUSES)[number];
export type EffectiveReasoning = {
  /** The resolved profile, or `none`. */
  profile: string;
  freshness: ReasoningFreshness;
  commitsSince?: number;
};
/** The limits that applied. An absent member means no limit, and zero is a limit of zero. */
export type ReadCaps = { rows?: number; bytes?: number; timeMs?: number };
export type ReceiptValidTime =
  | { kind: 'at'; instant_ms: number }
  | { kind: 'between'; start_ms: number; end_ms: number };
export type ReceiptSignature = { algorithm: string; keyId: string; value: string };
export type ReadReceiptV1 = {
  version: typeof READ_RECEIPT_VERSION;
  /** The dataset's name, without a branch. */
  dataset: string;
  datasetId?: string;
  /** The branch's name, `main` included. */
  branch: string;
  branchId?: string;
  /** The commit the read resolved to. */
  commit: number;
  evidenceSource: EvidenceSource;
  effectiveReasoning: EffectiveReasoning;
  completionStatus: CompletionStatus;
  caps: ReadCaps;
  // Reserved members, which no server of this version sends.
  meaningDigest?: string;
  validTime?: ReceiptValidTime;
  invalidationToken?: string;
  signature?: ReceiptSignature;
};

/** Durable ids that a page expects, which tell a reused name from the original. */
export type ScopeIds = { datasetId?: string; branchId?: string };
/** What a page asked to read. A null commit follows the branch's head. */
export type ReadScope = ScopeIds & { dataset: string; branch: string; commit: number | null };

/**
 * The state of a read as every page names it.
 *
 * - `ready`: a whole answer, current for its scope
 * - `stale`: a whole answer that is not known to be current
 * - `incomplete`: an answer that was cut, lacks an input or ran out of time
 * - `unavailable`: no answer, though one may be had later or with another request
 * - `unauthorized`: no answer, because the caller may not read it or has to sign in
 * - `unsupported`: no answer this page can use, from this server or its version
 */
export const READ_STATES = [
  'ready',
  'stale',
  'incomplete',
  'unavailable',
  'unauthorized',
  'unsupported',
] as const;
export type ReadState = (typeof READ_STATES)[number];
export type AnsweredState = Extract<ReadState, 'ready' | 'stale' | 'incomplete'>;
/** A settled read. Only an answered read has a receipt, and the others say why not. */
export type ReadOutcome =
  | { state: AnsweredState; receipt: ReadReceiptV1 }
  | { state: Exclude<ReadState, AnsweredState>; reason: string };

/** A receipt of a version that this page does not know. */
export class ReceiptVersionError extends Error {
  constructor(version: number) {
    super(`The server sent a read receipt of version ${version}, which this page cannot read.`);
    this.name = 'ReceiptVersionError';
  }
}

type Json = Record<string, unknown>;
/** The canonical form, so equal ids are equal strings. */
const UUID = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;
const isObject = (v: unknown): v is Json =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const isString = (v: unknown): v is string => typeof v === 'string';
const isUuid = (v: unknown) => isString(v) && UUID.test(v);
const isInteger = (v: unknown): v is number => Number.isSafeInteger(v);
const isCount = (v: unknown) => isInteger(v) && v >= 0;
const isOneOf = (all: readonly string[]) => (v: unknown) => isString(v) && all.includes(v);
const isValidTime = (v: unknown) =>
  isObject(v) &&
  ((v.kind === 'at' && isInteger(v.instant_ms)) ||
    (v.kind === 'between' &&
      isInteger(v.start_ms) &&
      isInteger(v.end_ms) &&
      v.start_ms < v.end_ms));

function check(o: Json, at: string, key: string, ok: (v: unknown) => boolean, optional = false) {
  if (optional && o[key] === undefined) return;
  if (!ok(o[key])) throw new Error(`The read receipt has no valid ${at}${key}.`);
}

/**
 * `value` as a receipt. Members this version does not know are kept and ignored.
 *
 * @throws ReceiptVersionError for another version, and an Error for a malformed receipt
 */
export function parseReadReceipt(value: unknown): ReadReceiptV1 {
  if (!isObject(value)) throw new Error('The read receipt is not an object.');
  if (isInteger(value.version) && value.version !== READ_RECEIPT_VERSION)
    throw new ReceiptVersionError(value.version);
  check(value, '', 'version', (v) => v === READ_RECEIPT_VERSION);
  check(value, '', 'dataset', isString);
  check(value, '', 'datasetId', isUuid, true);
  check(value, '', 'branch', isString);
  check(value, '', 'branchId', isUuid, true);
  check(value, '', 'commit', isCount);
  check(value, '', 'evidenceSource', isString);
  check(value, '', 'effectiveReasoning', isObject);
  const reasoning = value.effectiveReasoning as Json;
  check(reasoning, 'effectiveReasoning.', 'profile', isString);
  check(reasoning, 'effectiveReasoning.', 'freshness', isOneOf(REASONING_FRESHNESS));
  check(reasoning, 'effectiveReasoning.', 'commitsSince', isCount, true);
  check(value, '', 'completionStatus', isOneOf(COMPLETION_STATUSES));
  check(value, '', 'caps', isObject);
  for (const cap of ['rows', 'bytes', 'timeMs'])
    check(value.caps as Json, 'caps.', cap, isCount, true);
  check(value, '', 'meaningDigest', isString, true);
  check(value, '', 'validTime', isValidTime, true);
  check(value, '', 'invalidationToken', isString, true);
  check(value, '', 'signature', isObject, true);
  if (value.signature !== undefined)
    for (const key of ['algorithm', 'keyId', 'value'])
      check(value.signature as Json, 'signature.', key, isString);
  return value as ReadReceiptV1;
}

/** The scope of an API target, which is `dataset` or `dataset@branch`. */
export function readScope(
  target: string,
  commit: number | null = null,
  ids: ScopeIds = {},
): ReadScope {
  const { name, branch } = splitTarget(target);
  return { ...ids, dataset: name, branch, commit };
}

const sameId = (a?: string, b?: string) => a === undefined || b === undefined || a === b;

/**
 * Whether `receipt` answers `scope`, so that a late answer cannot pass for another scope's.
 * An id counts only when both sides have it, since a receipt may leave its ids out.
 */
export const answersScope = (receipt: ReadReceiptV1, scope: ReadScope): boolean =>
  receipt.dataset === scope.dataset &&
  receipt.branch === scope.branch &&
  sameId(receipt.datasetId, scope.datasetId) &&
  sameId(receipt.branchId, scope.branchId) &&
  (scope.commit === null || receipt.commit === scope.commit);

/**
 * The state of an answered read. `head` is the branch's newest known commit, which makes
 * an older answer stale only when the scope follows the head. An answer that is both
 * incomplete and stale is `incomplete`, and its receipt still says that it is stale.
 */
export function answeredState(
  receipt: ReadReceiptV1,
  scope: ReadScope,
  head: number | null = null,
): AnsweredState {
  if (receipt.completionStatus !== 'complete') return 'incomplete';
  const { freshness } = receipt.effectiveReasoning;
  if (freshness === 'stale' || freshness === 'unknown') return 'stale';
  if (scope.commit === null && head !== null && receipt.commit < head) return 'stale';
  return 'ready';
}

/** The outcome of a read that the server answered with `value` as its receipt. */
export function answeredRead(
  value: unknown,
  scope: ReadScope,
  head: number | null = null,
): ReadOutcome {
  let receipt: ReadReceiptV1;
  try {
    receipt = parseReadReceipt(value);
  } catch (e) {
    return {
      state: e instanceof ReceiptVersionError ? 'unsupported' : 'unavailable',
      reason: (e as Error).message,
    };
  }
  if (!answersScope(receipt, scope))
    return {
      state: 'unavailable',
      reason: 'The answer came from another dataset, branch or commit.',
    };
  return { state: answeredState(receipt, scope, head), receipt };
}

/** The outcome of a read that failed with `e`, or null for a cancelled read, which has none. */
export function failedRead(e: unknown): ReadOutcome | null {
  if (e instanceof Error && e.name === 'AbortError') return null;
  const status = e instanceof ApiError ? e.status : 0;
  const state =
    status === 401 || status === 403
      ? 'unauthorized'
      : status === 405 || status === 406 || status === 501
        ? 'unsupported'
        : 'unavailable';
  return { state, reason: e instanceof Error ? e.message : String(e) };
}
