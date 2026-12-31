import type { PollRetry } from '../poll';
import { ApiError, enc, json, jsonBody, workspaceRead } from './client';
import type { ReasonInputs } from './datasets';
import type { Term } from './query-results';
import type { ReasoningMode } from './sparql';
import type { Task } from './tasks';

export type ReasonProfile = 'rdfs' | 'owl-rl' | 'rules';

/** `GET /api/v1/datasets/{ds}/reasoning`: a SHACL-AF rule group's execution rounds. */
export type ReasoningRuleGroupInfo = {
  shapeOrder: number;
  order: number;
  rules: number;
  rounds: number;
};

/** `GET /api/v1/datasets/{ds}/reasoning`: incremental reasoning delta breakdown. */
export type ReasoningRunChanges = {
  explicitAdded: number;
  explicitRemoved: number;
  checked: number;
  removed: number;
  derived: number;
  source: string;
};

/** `GET /api/v1/datasets/{ds}/reasoning`: telemetry from the last materialization run. */
export type ReasoningRunInfo = {
  method: string;
  fallback?: string;
  inferredAdded: number;
  inferredRemoved: number;
  changes?: ReasoningRunChanges;
  peakBytes?: number;
  baseScans?: number;
  threads?: number;
  maxRounds?: number;
  ruleGroups?: ReasoningRuleGroupInfo[];
};

/** `GET /api/v1/datasets/{ds}/settings/reason-query`: OWL 2 QL profile compatibility summary. */
export type OwlQlStatus = {
  axioms?: number;
  outsideCount?: number;
  outside?: { type?: string; ofn?: string; rule?: string; message?: string }[];
  checkedAt?: number;
  untyped?: number;
  error?: string;
};

/** `GET /api/v1/datasets/{ds}/settings/reason-query`: the dataset's query-time reasoning configuration and cache stats. */
export type QueryReasoningConfig = {
  default?: ReasoningMode | 'false' | 'off' | boolean;
  profile?: string;
  requestedProfile?: string;
  rules?: string;
  /** The input graphs of a derivation on demand, in place of the recorded ones. */
  inputs?: Partial<ReasonInputs>;
  maxDerived?: number;
  maxRewriteBranches?: number;
  stale?: string;
  owlQl?: OwlQlStatus;
  tables?: Record<string, unknown>;
};

/** `GET /api/v1/datasets/{ds}/reasoning`: the recorded reasoning and whether it is up to date. */
export type ReasoningStatus = {
  profile: string;
  inferred: number;
  at: string;
  /** Commit the inferences were materialized at (null: unknown, e.g. older status). */
  commit: number | null;
  head: number;
  /** null: freshness unknown. */
  stale: boolean | null;
  commitsSince: number | null;
  staleReason?: string;
  auto: {
    enabled: boolean;
    /** `server`: --auto-reason; `dataset`: the dataset's own setting */
    source?: 'server' | 'dataset';
    debounceSeconds?: number;
    maxDelaySeconds?: number;
    scheduledAt?: string;
  };
  warnings: string[];
  run?: ReasoningRunInfo;
  vocabularies?: string[];
  geoDefaultGeometry?: boolean;
  inputs?: ReasonInputs;
  inputGraphs?: string[];
  watchedGraphs?: string[];
  imports?: unknown[];
  fetchedImports?: string[];
};

/** Parsed `Sparkles-Inferences` response header (sent only when not fresh). */
export type InferencesNotice = {
  stale: boolean | null;
  commitsSince: number | null;
};

export function parseInferencesHeader(v: string | null): InferencesNotice | undefined {
  if (!v) return undefined;
  const [state, ...params] = v.split(';').map((p) => p.trim());
  const since = params.find((p) => p.startsWith('commits-since='));
  const n = since ? Number(since.slice('commits-since='.length)) : NaN;
  return {
    stale: state === 'stale' ? true : null,
    commitsSince: Number.isFinite(n) ? n : null,
  };
}

export async function reasonStatus(ds: string, retry?: PollRetry): Promise<ReasoningStatus | null> {
  const body = await json<ReasoningStatus | { reasoning: null; head: number }>(
    `/api/v1/datasets/${enc(ds)}/reasoning`,
    { retry },
  );
  return body && 'profile' in body ? body : null;
}

/** The dataset's own automatic re-run setting (`PUT /api/v1/datasets/{ds}/settings/reason-auto`). */
export const setAutoReasoning = (ds: string, enabled: boolean) =>
  json<ReasoningStatus>(`/api/v1/datasets/${enc(ds)}/settings/reason-auto`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ enabled }),
  });

/** Drop the dataset's own setting: the server's `--auto-reason` applies again. */
export const clearAutoReasoning = (ds: string) =>
  json<ReasoningStatus>(`/api/v1/datasets/${enc(ds)}/settings/reason-auto`, { method: 'DELETE' });

/** Re-run the recorded profile (including custom rules). */
export const rerunReasoning = (ds: string, refreshImports?: boolean) =>
  json<Task>(`/api/v1/datasets/${enc(ds)}/reasoning`, jsonBody({ rerun: true, refreshImports }));

/** `GET /api/v1/datasets/{ds}/settings/reason-query`: the dataset's query-time reasoning setting and OWL 2 QL check. */
export async function queryReasoningStatus(
  ds: string,
  signal?: AbortSignal,
): Promise<QueryReasoningConfig | null> {
  try {
    return await json<QueryReasoningConfig>(
      `/api/v1/datasets/${enc(ds)}/settings/reason-query`,
      workspaceRead(signal),
    );
  } catch (e) {
    if (e instanceof ApiError && (e.status === 404 || e.status === 501)) return null;
    throw e;
  }
}

export const DIAGNOSTIC_CHECKS = [
  'nothing-member',
  'disjoint-classes',
  'all-disjoint-classes',
  'complement-classes',
  'max-cardinality-zero',
  'max-qualified-cardinality-zero',
  'same-different',
  'all-different',
  'functional-literal-conflict',
  'irreflexive-property',
  'asymmetric-property',
  'disjoint-properties',
  'all-disjoint-properties',
  'negative-property-assertion',
  'thing-empty',
  'literal-not-in-datatype',
  'unsatisfiable-class',
] as const;
export type DiagnosticCheck = (typeof DIAGNOSTIC_CHECKS)[number];

export type DiagnosticsReport = {
  diagnosticsFormat: 1;
  dataset: string;
  commit: number;
  computedAt: string;
  scope: {
    graph: 'default';
    inferences: {
      included: boolean;
      profile?: string;
      stale?: boolean | null;
      commitsSince?: number | null;
    };
    closure: 'subclass' | 'none';
  };
  status: 'violations-found' | 'none-found' | 'incomplete';
  note: string;
  checks: {
    id: string;
    rules: string[];
    severity: 'inconsistency' | 'warning';
    status: 'violations' | 'none' | 'truncated' | 'timeout' | 'error';
    findings: number;
    millis: number;
    error?: string;
  }[];
  findings: {
    check: string;
    rule: string;
    severity: 'inconsistency' | 'warning';
    focus: Term;
    evidence: Record<string, Term | Term[]>;
    basis: 'asserted' | 'uses-inferences';
    message: string;
    justification?: Justification | null;
    justificationComplete?: boolean;
  }[];
  justificationsComplete?: boolean;
  justificationChecks?: number;
};

export type DiagnosticFinding = DiagnosticsReport['findings'][number];
export type SupportFact = {
  triple: [Term, Term, Term];
  graph: 'default' | Term;
  role: 'schema' | 'assertion';
};
export type Justification = { facts: SupportFact[] };
export type JustificationResult = {
  class: string | null;
  finding: DiagnosticFinding | null;
  holds: boolean;
  justifications: Justification[];
  complete: boolean;
};
export type JustificationReport = {
  justificationFormat: 1;
  commit: number;
  results: JustificationResult[];
  checks: number;
  complete: boolean;
};
export type EntailmentDiff = {
  entailmentDiffFormat: 1;
  from: { selector: string; commit: number };
  to: { selector: string; commit: number };
  added: number;
  removed: number;
  sample: { added: [Term, Term, Term][]; removed: [Term, Term, Term][] };
  byPredicate: Record<string, { added: number; removed: number }>;
  byClass: Record<string, { added: number; removed: number }>;
  newFindings: DiagnosticFinding[];
  sampleTruncated: boolean;
  findingsComplete: boolean;
  warnings: string[];
};
export function entailmentDiff(
  ds: string,
  from: string,
  to: string,
  opts: { profile?: string; signal?: AbortSignal } = {},
): Promise<EntailmentDiff> {
  const query = new URLSearchParams({ from, to });
  if (opts.profile) query.set('profile', opts.profile);
  return json<EntailmentDiff>(`/api/v1/datasets/${enc(ds)}/reasoning/diff?${query}`, {
    signal: opts.signal,
    cache: 'no-store',
  });
}
export type JustificationInputs = {
  dataGraphs: string[];
  ontologyGraphs?: string[];
  imports?: 'none' | 'dataset' | 'fetch';
};

export function justify(
  ds: string,
  target: { finding?: DiagnosticFinding; class?: string; classes?: 'all' },
  opts: {
    at?: string;
    profile?: string;
    inputs?: JustificationInputs;
    signal?: AbortSignal;
  } = {},
): Promise<JustificationReport> {
  return json<JustificationReport>(`/api/v1/datasets/${enc(ds)}/reasoning/justify`, {
    ...jsonBody({
      ...target,
      at: opts.at,
      profile: opts.profile === 'asserted' ? 'rules' : opts.profile,
      rules: opts.profile === 'asserted' ? '' : undefined,
      inputs: opts.inputs,
    }),
    signal: opts.signal,
  });
}

export type DiagnosticsOptions = {
  checks?: string[];
  limit?: number;
  reasoning?: boolean;
  closure?: 'subclass' | 'none';
  justify?: boolean;
  signal?: AbortSignal;
};

/** `GET /api/v1/datasets/{ds}/reasoning/diagnostics`: OWL 2 RL inconsistency checks. */
export function diagnostics(ds: string, opts: DiagnosticsOptions = {}): Promise<DiagnosticsReport> {
  const p = new URLSearchParams();
  if (opts.checks?.length) p.set('checks', opts.checks.join(','));
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  if (opts.closure) p.set('closure', opts.closure);
  if (opts.justify) p.set('justify', 'true');
  const qs = p.toString();
  return json<DiagnosticsReport>(
    `/api/v1/datasets/${enc(ds)}/reasoning/diagnostics${qs ? `?${qs}` : ''}`,
    {
      signal: opts.signal,
    },
  );
}
