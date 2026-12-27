import type {
  RDF,
  OperationOptions,
  QuerySetting,
  DescribeOptions,
  QueryOptions,
  UpdateOptions,
  CommitReceipt,
} from '@sparkles-rdf/common';

export type Configuration = Record<string, unknown>;
/** What a clone made with `jobs: true` took of its source's job records. */
export interface ClonedJobs {
  /** The runs copied, ended ones included. */
  runs: number;
  /** The copied runs that had not ended, which wait paused in the clone. */
  paused: number;
  /** The outbox deliveries copied. */
  deliveries: number;
  /** The recurring jobs copied, all paused. */
  schedules: number;
  /** The runs of maintained analyses, which are not copied. */
  skipped: number;
}
/** A claimed job run and its lease. The bearer token is returned only here. */
export interface JobLease {
  run: string;
  attempt: string;
  number: number;
  generation: number;
  version: bigint;
  token: string;
  leaseExpiresMs: number;
  definition: string;
  kind: string;
  kindVersion: number;
  payload: unknown;
  checkpoint?: string;
  inputs: { branchId: string; seq: bigint }[];
  graphs: string[];
}
/** The result of a `quads` run. */
export interface JobPublication {
  /** A UUID that the worker keeps across retries of this publication. */
  operation: string;
  /** N-Quads lines, one quad each, in the definition's graphs. */
  insert?: string[];
  delete?: string[];
  checkpoint?: string;
  message?: string;
  deliveries?: {
    destination: string;
    eventType: string;
    schemaVersion: number;
    payload: unknown;
    stream?: string;
  }[];
  expectedVersion?: number | bigint;
}
/** The receipt of a publication. */
export interface JobPublished {
  run: string;
  publication: string;
  commit: bigint;
  committed: boolean;
  version: bigint;
  inserted: bigint;
  deleted: bigint;
  replayed: boolean;
}
export interface JobFailure {
  /** A diagnostic that the worker has redacted. */
  reason: string;
  /** Whether another attempt may succeed. */
  transient?: boolean;
  retryAfterMs?: number;
  expectedVersion?: number | bigint;
}
export type InferenceProfile = 'auto' | 'rdfs' | 'rdfs-simple' | 'owl-rl' | 'owl-ql' | 'rules';
/** The dataset's query-time reasoning setting in its HTTP JSON form. */
export interface InferencePolicy {
  default?: 'false' | 'materialized' | 'demand' | 'auto';
  profile?: InferenceProfile;
  requestedProfile?: InferenceProfile;
  rules?: string;
  inputs?: Configuration;
  budget?: { maxDerived?: number; maxMillis?: number; maxUnion?: number };
  stale?: 'derive' | 'allow';
  queryReasoningFormat?: number;
}
export interface CommitInfo {
  seq: bigint;
  parent?: bigint | null;
  kind: string;
  quads: bigint;
  inserted: bigint;
  deleted: bigint;
  timestamp: string;
  message?: string;
}
export interface DatasetInfo {
  id: string;
  branch: string;
  quads: bigint;
  head: CommitInfo;
}
export interface SnapshotInfo {
  name: string;
  seq: bigint;
  commit: CommitInfo | null;
  createdMs: number;
  note: string | null;
  expiresMs: number | null;
  reconstructable: boolean;
  warm: boolean;
}
export interface BranchInfo {
  name: string;
  id: string;
  protected: boolean;
  note?: string;
  head: CommitInfo;
  upstream?: string;
}
/** What relinking a branch to main's index did. */
export interface RelinkResult {
  generation: string;
  quads: bigint;
  baseCommit: bigint;
  caughtUpCommits: bigint;
  abandoned?: string;
  mode: string;
  lockMs: number;
  buildMs: number;
  totalMs: number;
  [key: string]: unknown;
}
export interface MergeResult {
  merged: boolean;
  upToDate?: boolean;
  report?: Configuration;
  conflicts?: Configuration;
}
export interface GuardOutcome {
  installed: boolean;
  removed?: boolean;
  validation?: Configuration;
}
export interface ValidationReport {
  conforms: boolean;
  results: Configuration[];
  turtle?: string;
  warnings?: string[];
}
export interface Change {
  op: 'add' | 'remove';
  quad: RDF.Quad;
}
export interface CommitChanges {
  commit: CommitInfo;
  added: bigint;
  removed: bigint;
  complete: boolean;
  changes: Change[];
}
export interface ChangePage {
  after: bigint;
  next: bigint;
  head: CommitInfo;
  commits: CommitChanges[];
}
export interface HistoryStatus {
  head: bigint;
  reconstructable: [bigint, bigint][];
  bytes: bigint;
  firstCommit: bigint;
  snapshots: number;
  generations: Configuration[];
  [key: string]: unknown;
}
export type AdminCall = <T>(
  op: string,
  args?: Configuration,
  options?: UpdateOptions,
  lock?: boolean,
) => Promise<T>;
export interface Setting<T = Configuration> {
  get(options?: OperationOptions): Promise<T>;
  set(value: T, options?: UpdateOptions): Promise<unknown>;
  reset(options?: UpdateOptions): Promise<unknown>;
}

/** What a graph overview request groups and how (see "Graph overview" in API.md). */
export interface GroupsRequest {
  /**
   * A class IRI, or a group id from an earlier answer. It is left out only with
   * `by: { reports }`, which groups the whole dataset.
   */
  within?: { class: string } | { group: string };
  by?:
    | 'auto'
    | 'members'
    | { community: string }
    | { property: string; buckets?: number }
    /**
     * The GraphRAG community hierarchy (C22), starting at `level`, which is 0 by default.
     * `graph` is the reports graph and defaults to `urn:x-sparkles:graphrag:reports`.
     */
    | { reports: { level?: number; graph?: string } };
  /** Groups or members, 1 to 5,000 (the default). */
  limit?: number;
  /** A commit, a time or a named snapshot (`snapshot:<name>`). */
  at?: number | bigint | Date | string;
}
/** The options of `graph.groups`: those of a query that bear on the view and the budgets. */
export type GroupsOptions = Omit<
  QueryOptions,
  'at' | 'execution' | 'allowMaterialization' | 'bindings' | 'factory' | 'batchSize' | 'batchBytes'
>;
/** A GraphRAG report's review status (C22). */
export type GroupReportStatus = 'unreviewed' | 'reviewed' | 'rejected' | 'stale' | 'failed';
/** The answer of `graph.groups`. `commit` is the commit the answer was computed at. */
export interface GroupsAnswer {
  commit: bigint;
  within: {
    class?: string;
    group?: string;
    size: number;
    /**
     * The reports graph of a GraphRAG grouping, absent when the caller may not read it, and
     * the level it started at.
     */
    reports?: { graph?: string; level: number };
    community?: string;
    level?: number;
    title?: string;
    folded?: boolean;
  };
  grouping: {
    kind: 'members' | 'values' | 'ranges' | 'communities' | 'reports';
    predicate: string | null;
    level?: number;
  };
  communities: boolean;
  groups: {
    id: string;
    label: string;
    size: number;
    top: { iri: string; label?: string }[];
    /** The community of a GraphRAG group, null for the members that no child holds. */
    community?: string | null;
    level?: number;
    /** The number of communities one level below. */
    children?: number;
    /** The community's report, null when it has none. */
    report?: { iri: string; title: string | null; status: GroupReportStatus | null } | null;
    /** True for the members that no community below holds. */
    folded?: boolean;
  }[];
  members?: { iri: string; label?: string; class?: string }[];
  edges: { source: string; target: string; predicate: string | null; count: number }[];
  truncated: boolean;
  note?: string;
  /** False for a GraphRAG grouping that the caller may not read or that has no reports. */
  available?: boolean;
  unavailable?: 'access' | 'none';
  reason?: string;
  levels?: { level: number; communities: number }[];
}
export interface MappingInputs {
  sources?: Record<string, string>;
  connections?: Record<string, string>;
  directory?: string;
  base?: string;
}
export type MappingRunOptions = MappingInputs &
  UpdateOptions & {
    version?: number | bigint;
    replace?: boolean;
    author?: string;
    message?: string;
  };
export interface MappingRun {
  receipt: CommitReceipt;
  stats: { rows: bigint; quads: bigint; warnings: string[]; joins: string[] };
}

export type MemoryRead = Configuration & {
  branch?: string;
  graphs?: string[];
  atCommit?: number | bigint;
  timeoutSeconds?: number;
};
export type MemoryTimeline = MemoryRead & {
  entity: string;
  predicates?: string[];
  validAt?: string;
  validBetween?: [string, string];
  verdicts?: ('definite' | 'possible' | 'unknown' | 'outside')[];
  includeSuperseded?: boolean;
  order?: 'recorded' | 'valid';
  limit?: number;
};
export type MemoryResult = Configuration & { dataset: string; branch?: string; commit: bigint };
export type MemoryAssertion = Configuration & {
  graph?: string;
  branch?: string;
  facts?: (Configuration & { s: string; p: string; o: string })[];
  dryRun?: boolean;
  ifHead?: number | bigint;
  idempotencyKey?: string;
};
export type ShapeTemplateRequest = {
  branch?: string;
  shapesGraph?: string;
  class?: string;
  graph?: string;
  subject?: string;
  values?: Record<string, string[]>;
  timeoutSeconds?: number;
};

/** RDF terms in N-Triples syntax, with null for an unbound column. */
export interface ViewRow {
  terms: (string | null)[];
  count: number;
  position?: number | null;
}
export type LiveEvent =
  | {
      event: 'snapshot' | 'reset';
      commit: bigint;
      vars: string[];
      rows: ViewRow[];
      value: boolean | null;
    }
  | { event: 'diff'; commit: bigint; from: bigint; added: ViewRow[]; removed: ViewRow[] }
  | { event: 'diff'; commit: bigint; from: bigint; value: boolean }
  | { event: 'error'; code: string; message: string };
