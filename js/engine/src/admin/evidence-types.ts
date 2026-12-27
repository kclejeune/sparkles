import type { OperationOptions } from '@sparkles-rdf/common';
import type { Configuration } from './types.js';

/** Evidence settings status and currently protected or detached role graphs (spec C25). */
export interface EvidenceSettingsStatus {
  settings: Configuration;
  digest: string | null;
  revision: bigint;
  managed: string[];
  detached: string[];
}
/** One commit named by a durable evidence source hold. */
export interface EvidenceHoldCommit {
  branch: string | null;
  branchId: string;
  commit: bigint;
}
/** A durable evidence source hold. */
export interface EvidenceHold {
  id: string;
  owner: string;
  created: string;
  commits: EvidenceHoldCommit[];
}
/** A page of evidence source holds. */
export interface EvidenceHoldsPage {
  holds: EvidenceHold[];
  next: string | null;
  heldCommits: number;
  maxCommits: number;
}
/** The result of acquiring a durable evidence source hold. */
export interface EvidenceHoldAcquired {
  created: boolean;
  hold: EvidenceHold;
}
/** Common options for evidence operations targeting a branch and principal. */
export type EvidenceWriteOptions = OperationOptions & {
  branch?: string;
  principal?: string;
  author?: string;
};
/** Options for read-only evidence operations targeting an optional branch. */
export type EvidenceReadOptions = OperationOptions & {
  branch?: string;
};
/** Dry-run preview summary of an evidence write operation. */
export interface EvidenceDryRun {
  wouldCommit: boolean;
  inserted: bigint;
  deleted: bigint;
  error: string | null;
}
/** One record created or matched by an evidence proposal. */
export interface EvidenceProposedRecord {
  key: string;
  kind: string;
  iri: string;
  graph: string;
  recordDigest: string;
  existing: boolean;
}
/** Outcome of proposing claims and evidence records. */
export interface EvidenceProposeResult {
  operation: string;
  committed: boolean;
  replayed: boolean;
  commit: bigint;
  branchId: string;
  firstAvailableAt: string | null;
  hold: string | null;
  records: EvidenceProposedRecord[];
  dryRun?: EvidenceDryRun;
}
/** A triple added to or removed from an evidence projection graph. */
export interface EvidenceProjectionChange {
  output: string;
  triple: string;
}
/** A new revision of a matching policy's resolution map. */
export interface EvidenceMapChange {
  policy: string;
  revision: string;
  number: bigint;
  previous: string | null;
  decisionsAdded: string[];
  decisionsEnded: string[];
  entities: string[];
}
/** Supports, projected triples and map revisions changed by a review or withdrawal. */
export interface EvidenceChanged {
  supportsAdded: string[];
  supportsEnded: string[];
  inserted: EvidenceProjectionChange[];
  removed: EvidenceProjectionChange[];
  map?: EvidenceMapChange;
}
/** One recorded review decision. */
export interface EvidenceDecisionResult {
  key: string;
  iri: string;
  target: string;
  disposition: string;
  supersedes: string | null;
  support: string | null;
  notProjected: string | null;
  conflicts: string[];
}
/** Outcome of reviewing claims or identity proposals under a policy. */
export interface EvidenceReviewResult {
  operation: string;
  committed: boolean;
  replayed: boolean;
  commit: bigint;
  branchId: string;
  decisions: EvidenceDecisionResult[];
  changed: EvidenceChanged;
  mapRevision: string | null;
  dryRun?: EvidenceDryRun;
}
/** One recorded claim withdrawal. */
export interface EvidenceWithdrawalResult {
  key: string;
  iri: string | null;
  target: string;
  existing: boolean;
}
/** Outcome of withdrawing claim occurrences. */
export interface EvidenceWithdrawResult {
  operation: string;
  committed: boolean;
  replayed: boolean;
  commit: bigint;
  branchId: string;
  withdrawals: EvidenceWithdrawalResult[];
  changed: EvidenceChanged;
  dryRun?: EvidenceDryRun;
}
/** A verified stored-fact reference. */
export interface EvidenceResolvedStoredFact {
  key: string;
  storedFact: {
    datasetId: string;
    branchId: string;
    commit: bigint;
    servedBy: string;
    graph: string | null;
    reifier: string | null;
  };
}
/** Verified character span of a resolved passage record. */
export interface EvidenceResolvedSpan {
  rendition: string;
  start: bigint;
  end: bigint;
  textDigest: string;
}
/** A verified authenticated evidence record reference. */
export interface EvidenceResolvedRecord {
  key: string;
  record: {
    iri: string;
    kind: string;
    graph: string;
    receipt: {
      iri: string;
      datasetId: string;
      branchId: string;
      commit: bigint;
    };
    contentDigest: string | null;
    recordDigest: string | null;
    span: EvidenceResolvedSpan | null;
  };
}
/** One resolved reference returned by `evidence.resolve`. */
export type EvidenceResolvedReference = EvidenceResolvedStoredFact | EvidenceResolvedRecord;
/** Claim verdicts at one recorded state and valid-time selection. */
export interface EvidenceValidityResult {
  datasetId: string;
  branchId: string;
  commit: bigint;
  profile: number;
  profileDigest: string;
  candidate: { name: string; version: bigint; digest: string };
  candidateDigest: string;
  claimGraphs: string[];
  validTime:
    | { kind: 'at'; instant_ms: number }
    | { kind: 'between'; start_ms: number; end_ms: number };
  verdictPolicy: string | { outsideOnly: { include_unknown: boolean } } | null;
  rows: {
    bindings: Record<string, string | null>;
    temporalVerdict: 'definite' | 'possible' | 'unknown' | 'outside';
    sourceRevision: string | null;
    interval: string | null;
    reason: string | null;
  }[];
}

/** Outcome of resolving stored-fact and record references. */
export interface EvidenceResolveResult {
  resolved: EvidenceResolvedReference[];
}
/** Review state, current decision and origin of one claim occurrence. */
export interface EvidenceClaimOccurrence {
  claim: string;
  graph: string;
  state: 'accepted' | 'rejected' | 'needs-evidence' | 'unreviewed' | 'withdrawn';
  decision: string | null;
  decisionVersion: number | null;
  kind: 'reported' | 'observation' | 'hypothesis' | 'preference';
  polarity: 'positive' | 'negative' | 'uncertain';
  proposition: string;
  revision: string | null;
  source: string | null;
  by: string | null;
  origin: 'instructions' | 'source';
}
/** Outcome of reading claim states under a review policy. */
export interface EvidenceClaimStatesResult {
  policy: string;
  commit: bigint;
  claims: (EvidenceClaimOccurrence | null)[];
}
/** Resolution of one entity through a matching policy's resolution map. */
export interface EvidenceResolvedEntity {
  entity: string;
  representative: string;
  members: string[];
  membersComplete: boolean;
  decisions: string[];
}
/** Outcome of resolving entities under a matching policy. */
export interface EvidenceEntitiesResult {
  policy: string;
  revision: string | null;
  number: bigint;
  commit: bigint;
  entities: EvidenceResolvedEntity[];
}
/** One authenticated assessment depending on a changed record. */
export interface EvidenceDependent {
  assessment: string;
  graph: string;
  on: string;
  dependence: 'target' | 'used';
  depth: number;
}
/** Outcome of finding dependent assessments. */
export interface EvidenceDependentsResult {
  commit: bigint;
  dependents: EvidenceDependent[];
}
