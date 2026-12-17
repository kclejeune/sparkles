import { RdfSyntaxError, unsigned, type UpdateOptions } from '@sparkles-rdf/common';
import type { components } from './openapi.js';

export type UpdatePreviewOptions = Omit<UpdateOptions, 'dryRun'> & {
  /** Maximum number of changed quads to list, from 0 through 10,000. */
  changes?: number;
};

type PreviewReport = components['schemas']['DryRunReport'];
type PreviewCommit = PreviewReport['commit'];
type Outcome = PreviewReport['outcome'];

export interface UpdatePreview extends Omit<
  PreviewReport,
  'head' | 'commit' | 'graphs' | 'changes'
> {
  head: bigint;
  /** Exact byte counts alongside the legacy numeric quota fields. */
  quotaBytes: {
    limit?: bigint;
    requested?: bigint;
    storage: { limit?: bigint; used?: bigint; projected?: bigint };
  };
  commit: Pick<
    PreviewCommit,
    | 'bulk'
    | 'digest'
    | 'exact'
    | 'generation'
    | 'kind'
    | 'message'
    | 'reconstructed'
    | 'ref'
    | 'timestamp'
    | 'unvalidated'
  > & {
    [key: string]: unknown;
    seq: bigint;
    parent: bigint | null;
    inserted?: bigint;
    deleted?: bigint;
    quads?: bigint;
  };
  graphs: { graph: string | null; inserted: bigint; deleted: bigint }[];
  changes?: Omit<NonNullable<PreviewReport['changes']>, 'total'> & { total: bigint };
}

function record(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

export const previewMediaType = 'application/vnd.sparkles.update-preview+json';

export function advertisesPreview(document: unknown): boolean {
  let entry = record(document);
  for (const key of ['paths', '/{ds}/update', 'post', 'requestBody', 'content', previewMediaType])
    entry = record(entry?.[key]);
  return entry !== undefined;
}

const previewStatus = {
  commit: 200,
  'no-change': 200,
  'precondition-failed': 412,
  rejected: 422,
  'storage-refused': 507,
} satisfies Record<Outcome, number>;

export function previewOutcome(response: Response): Outcome | undefined {
  const outcome = response.headers.get('sparkles-dry-run-outcome') as Outcome | null;
  if (
    response.headers.get('sparkles-dry-run') === 'true' &&
    outcome &&
    Object.hasOwn(previewStatus, outcome) &&
    previewStatus[outcome] === response.status
  )
    return outcome;
}

function invalid(): never {
  throw new RdfSyntaxError('Expected a confirmed Sparkles update preview');
}

function count(value: unknown, field: string): bigint {
  if (typeof value !== 'number') invalid();
  return BigInt(unsigned(value, `Preview ${field}`));
}

type FieldCheck = (value: unknown) => boolean;

const string = (value: unknown) => typeof value === 'string';
const boolean = (value: unknown) => typeof value === 'boolean';
const integer = (value: unknown): value is number =>
  typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
const quotaBytes = (value: unknown): boolean =>
  integer(value) || (typeof value === 'bigint' && value >= 0n && value <= 0xffffffffffffffffn);
const literalTrue = (value: unknown) => value === true;
const optional =
  (check: FieldCheck): FieldCheck =>
  (value) =>
    value === undefined || check(value);
const nullable =
  (check: FieldCheck): FieldCheck =>
  (value) =>
    value === null || check(value);
const strings =
  (...allowed: string[]): FieldCheck =>
  (value) =>
    typeof value === 'string' && allowed.includes(value);
const list =
  (check: FieldCheck): FieldCheck =>
  (value) =>
    Array.isArray(value) && value.every(check);

function fields(value: unknown, checks: Record<string, FieldCheck>): boolean {
  const entries = record(value);
  return (
    entries !== undefined && Object.entries(checks).every(([key, check]) => check(entries[key]))
  );
}

const commitFields = {
  bulk: boolean,
  generation: string,
  kind: string,
  ref: string,
  digest: optional(string),
  exact: optional(boolean),
  message: optional(string),
  reconstructed: optional(literalTrue),
  timestamp: optional(string),
  unvalidated: optional(literalTrue),
};
const storageFields = {
  status: strings('fits', 'refused'),
  limit: optional(quotaBytes),
  used: optional(quotaBytes),
  projected: optional(quotaBytes),
  budget: optional(string),
  code: optional(string),
  error: optional(string),
};
const preconditionFields = { status: strings('passed', 'failed'), error: optional(string) };
const quadFields = {
  graph: nullable(string),
  op: strings('+', '-'),
  subject: string,
  predicate: string,
  object: string,
};
const severityFields = { violation: integer, warning: integer, info: integer };
const validationFields = {
  language: strings('shacl', 'shex', 'combined'),
  status: strings('passed', 'warned', 'rejected', 'skipped', 'bypassed'),
  mode: strings('reject', 'warn', 'off'),
  strategy: strings('full', 'incremental', 'none'),
  threshold: strings('violation', 'warning', 'info'),
  conforms: boolean,
  blocking: integer,
  total: integer,
  bySeverity: (value: unknown) => fields(value, severityFields),
  limit: integer,
  truncated: boolean,
  millis: integer,
  results: list((value) => record(value) !== undefined),
  shapesError: optional(string),
  introduced: optional(integer),
  focusNodes: optional(integer),
  fallback: optional(string),
  head: optional(integer),
  kind: optional(string),
};

function validation(value: unknown, depth = 0): boolean {
  return (
    depth < 64 &&
    fields(value, validationFields) &&
    optional(list((guard) => validation(guard, depth + 1)))(record(value)?.guards)
  );
}

function rdfTerm(value: unknown, depth = 0): boolean {
  const term = record(value);
  if (
    !term ||
    depth >= 64 ||
    !fields(term, {
      datatype: optional(string),
      'its:dir': optional(strings('ltr', 'rtl')),
      'xml:lang': optional(string),
    })
  )
    return false;
  if (term.type === 'triple') {
    const component = (part: unknown) => rdfTerm(part, depth + 1);
    return fields(term.value, { subject: component, predicate: component, object: component });
  }
  return strings('uri', 'bnode', 'literal')(term.type) && string(term.value);
}

const triple: FieldCheck = (value) =>
  Array.isArray(value) && value.length === 3 && value.every((term) => rdfTerm(term));
const countMap: FieldCheck = (value) => {
  const counts = record(value);
  return (
    counts !== undefined &&
    Object.values(counts).every((count) => fields(count, { added: integer, removed: integer }))
  );
};
const entailmentSide: FieldCheck = (value) => fields(value, { commit: integer, selector: string });
const support: FieldCheck = (value) =>
  fields(value, {
    graph: (graph) => graph === 'default' || rdfTerm(graph),
    role: strings('schema', 'assertion'),
    triple,
  });
const finding: FieldCheck = (value) =>
  fields(value, {
    basis: strings('asserted', 'uses-inferences'),
    check: string,
    evidence: (evidence) => {
      const entries = record(evidence);
      return (
        entries !== undefined &&
        Object.values(entries).every((entry) =>
          Array.isArray(entry) ? entry.every((term) => rdfTerm(term)) : rdfTerm(entry),
        )
      );
    },
    focus: rdfTerm,
    justification: optional(nullable((proof) => fields(proof, { facts: list(support) }))),
    justificationComplete: optional(boolean),
    message: string,
    rule: string,
    severity: strings('inconsistency', 'warning'),
  });
const entailmentFields = {
  added: integer,
  byClass: countMap,
  byPredicate: countMap,
  entailmentDiffFormat: (value: unknown) => value === 1,
  findingsComplete: boolean,
  from: entailmentSide,
  newFindings: list(finding),
  removed: integer,
  sample: (value: unknown) => fields(value, { added: list(triple), removed: list(triple) }),
  sampleTruncated: boolean,
  to: entailmentSide,
  warnings: list(string),
};
const reportFields = {
  branch: optional(string),
  branchId: optional(string),
  dataset: string,
  datasetId: string,
  storage: (value: unknown) => fields(value, storageFields),
  precondition: optional((value) => fields(value, preconditionFields)),
  validation: optional(validation),
  entailments: optional(nullable((value) => fields(value, entailmentFields))),
  entailmentsUnavailable: optional(string),
  error: optional(string),
  code: optional(string),
  budget: optional(string),
  limit: optional(quotaBytes),
  requested: optional(quotaBytes),
};

function matchesOutcome(report: PreviewReport): boolean {
  const storageRefused = report.storage.status === 'refused';
  const preconditionFailed = report.precondition?.status === 'failed';
  const guardRejected = report.validation?.status === 'rejected';

  // C15 reports the first refusal a write would hit and can include later failures.
  // Storage-stage details and graph-restricted guard results stay on the server.
  switch (report.outcome) {
    case 'precondition-failed':
      return preconditionFailed;
    case 'storage-refused':
      return storageRefused;
    case 'rejected':
      return (
        report.wouldCommit &&
        !preconditionFailed &&
        (report.validation === undefined || guardRejected) &&
        !(report.commit.bulk && storageRefused)
      );
    case 'commit':
      return report.wouldCommit && !storageRefused && !preconditionFailed && !guardRejected;
    case 'no-change':
      // The named update route skips the guard when there is no candidate commit.
      return !report.wouldCommit && !storageRefused && !preconditionFailed && !guardRejected;
  }
}

export async function readUpdatePreview(response: Response): Promise<UpdatePreview> {
  const outcome = previewOutcome(response);
  const mediaType = response.headers.get('content-type')?.split(';')[0].trim().toLowerCase();
  if (!outcome || mediaType !== 'application/json') {
    await response.body?.cancel();
    invalid();
  }
  let wire: unknown;
  try {
    wire = JSON.parse(await response.text(), (key, value, context?: { source?: string }) => {
      if (
        ['limit', 'requested', 'used', 'projected'].includes(key) &&
        typeof value === 'number' &&
        !Number.isSafeInteger(value) &&
        context?.source &&
        /^\d{1,20}$/.test(context.source)
      )
        return BigInt(context.source);
      return value;
    });
  } catch (e) {
    if (e instanceof SyntaxError) invalid();
    throw e;
  }
  const body = record(wire);
  const commit = record(body?.commit);
  if (
    !body ||
    !commit ||
    body.dryRun !== true ||
    body.committed !== false ||
    body.outcome !== outcome ||
    (response.status !== 200 && typeof body.error !== 'string') ||
    typeof body.wouldCommit !== 'boolean' ||
    !fields(body, reportFields) ||
    !fields(commit, commitFields) ||
    !Array.isArray(body.graphs)
  )
    invalid();
  // Keep the existing number fields for callers that use them in arithmetic.
  function exact<T extends string>(object: Record<string, unknown>, keys: T[]) {
    const result: Partial<Record<T, bigint>> = {};
    for (const key of keys) {
      const value = object[key];
      if (typeof value === 'number' || typeof value === 'bigint') {
        result[key] = BigInt(value);
        object[key] = Number(value);
      }
    }
    return result;
  }
  const quotaBytes = {
    ...exact(body, ['limit', 'requested']),
    storage: exact(record(body.storage)!, ['limit', 'used', 'projected']),
  };
  const report = body as PreviewReport;
  if (!matchesOutcome(report)) invalid();
  const graphs = body.graphs.map((value: unknown) => {
    const row = record(value);
    if (!row || (row.graph !== null && typeof row.graph !== 'string')) invalid();
    return {
      graph: row.graph,
      inserted: count(row.inserted, 'graph inserted'),
      deleted: count(row.deleted, 'graph deleted'),
    };
  });
  const preview: UpdatePreview = {
    ...report,
    quotaBytes,
    head: count(body.head, 'head'),
    commit: {
      ...report.commit,
      seq: count(commit.seq, 'commit sequence'),
      parent: commit.parent === null ? null : count(commit.parent, 'commit parent'),
      inserted: commit.inserted === undefined ? undefined : count(commit.inserted, 'inserted'),
      deleted: commit.deleted === undefined ? undefined : count(commit.deleted, 'deleted'),
      quads: commit.quads === undefined ? undefined : count(commit.quads, 'quads'),
    },
    graphs,
    changes: undefined,
  };
  if (body.changes !== undefined) {
    const changes = record(body.changes);
    if (
      !changes ||
      !Array.isArray(changes.quads) ||
      !changes.quads.every((quad: unknown) => fields(quad, quadFields)) ||
      !integer(changes.limit) ||
      changes.limit > 10_000 ||
      changes.quads.length > changes.limit ||
      typeof changes.truncated !== 'boolean'
    )
      invalid();
    const total = count(changes.total, 'total changes');
    if (total < changes.quads.length || changes.truncated !== total > changes.quads.length)
      invalid();
    preview.changes = { ...report.changes!, total };
  }
  return preview;
}
