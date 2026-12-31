import type { AtInfo } from './history';
import type { InferencesNotice } from './reasoning';
import type { Derivation } from './sparql';

export type Term =
  | { type: 'uri'; value: string }
  | { type: 'bnode'; value: string }
  | {
      type: 'literal';
      value: string;
      datatype?: string;
      'xml:lang'?: string;
      'its:dir'?: 'ltr' | 'rtl';
    }
  | { type: 'triple'; value: { subject: Term; predicate: Term; object: Term } };

export type PlanNode = {
  /** On the root only: 2 for a plan deeper than 256 levels, whose nodes have no `id`. Absent in format 1. */
  planFormat?: number;
  operator: string;
  description: string;
  columns: string[];
  sortedOn: string[];
  estimatedRows: number;
  estimatedCost: number;
  actualRows: number;
  timeMs: number;
  cached: boolean;
  children: PlanNode[];
  /** Operator counters (spatial operators: candidates, refined, matched, treeNodesVisited, index, fallback; expressions per distinct value: exprCacheHits, exprCacheMisses, exprCacheSkipped). */
  counters?: Record<string, number | string | boolean>;
  /** Notes about the plan (root only). */
  warnings?: PlanWarning[];
  /** The node id, the path of child indexes from the root (`0.1.2`). */
  id?: string;
  /** Why the node did not run. */
  skipped?: string;
  /** A `LIMIT`, `ASK` or `EXISTS` stopped it once it had enough rows. */
  stoppedEarly?: boolean;
  /** `false` when a failure cut its counts short. */
  complete?: boolean;
  /** How often it ran, when more than once. */
  runs?: number;
  /** Filters a range scan or index join applies itself. */
  pushedFilters?: string[];
  /** The estimate is a constant guess (`SERVICE`). */
  estimateGuessed?: boolean;
  /** The triple patterns and paths of the query the node reads, in query order (U04 §11.3). */
  patterns?: { s: string; p: string; o: string; graph?: string; occurrence: number }[];
  /** On a filter, the query variables its expression reads. */
  filterVars?: string[];
  /** On a join, the query variables it joins on. */
  joinVars?: string[];
  /** From a streamed plan: whether the operator materializes its input, and why. */
  materializes?: boolean;
  reason?: string | null;
};

/** A node of a streamed plan (`meta.plan` of a streamed result). */
export type CursorPlan = {
  /** On the root only: 2 for a plan deeper than 256 levels, whose nodes have no `id`. Absent in format 1. */
  planFormat?: number;
  id?: string;
  operator: PlanNode;
  materializes: boolean;
  fullInputBeforeOutput: boolean;
  growingState: boolean;
  complete: boolean;
  reason?: string | null;
  children: CursorPlan[];
};

/** `geo-not-pushed`, `geo-index-building`, `geo-not-built`, … */
export type PlanWarning = { code: string; message: string };

export type Timing = {
  parseMs: number;
  planMs: number;
  execMs: number;
  serializeMs: number;
  totalMs: number;
};

export type QueryType = 'SELECT' | 'ASK' | 'CONSTRUCT' | 'DESCRIBE';

export type SparklesResult = {
  queryType: QueryType;
  vars?: string[];
  rows?: (Term | null)[][];
  boolean?: boolean;
  triples?: [Term, Term, Term][];
  /** Statements following `triples` in wire order. A null graph denotes the default graph. */
  quads?: [Term, Term, Term, Term | null][];
  meta: {
    /**
     * The answer's row count, or null when the server streamed it and stopped after
     * `sentRows` rows (`status: 'stopped'`), so that there may be more.
     */
    totalRows: number | null;
    sentRows: number;
    /** The browser retained only complete rows up to its own limit. */
    truncated?: 'rows' | 'bytes';
    describeTruncated?: boolean;
    /** Present on a streamed answer: whether the server produced every row. */
    status?: 'complete' | 'stopped';
    timing: Timing;
    plan: PlanNode;
    /** Peak estimated memory of intermediate results; absent on older servers. */
    memory?: { peakBytes: number };
    /** The commit the query read (absent on servers that predate commits). */
    commit?: number;
    datasetId?: string;
    /**
     * The read receipt of a query with `receipt`, for `answeredRead` to check. A server
     * that predates receipts sends none. A browser cutoff can drop trailing metadata.
     */
    readReceipt?: unknown;
    /** The truncated browser preview does not contain the requested read receipt. */
    missingPreviewReceipt?: boolean;
    /** Sparkles-Graph-Scope binds the union setting and the selected graphs to this run. */
    graphScope?: string;
  };
  /** From the `Sparkles-Inferences` header: the result used outdated inferences. */
  inferences?: InferencesNotice;
  /** From the `Sparkles-Reasoning` header: what query-time reasoning derived. */
  derivation?: Derivation;
  /** From the `Sparkles-At` headers: the state a query with `at` read. */
  at?: AtInfo;
};

export type ExplainResult = { algebra: string; plan: PlanNode };
