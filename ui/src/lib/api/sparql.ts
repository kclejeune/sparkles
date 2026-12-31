import { MAIN, splitTarget } from '../branches';
import { downloadFormats, resultLength } from '../query-result';
import { boundedDownload, readPreview, RESULT_BYTES, type Preview } from '../query-stream';
import { boundedText, enc, json, request, SPARKLES_JSON, workspaceRead } from './client';
import { receiptOf, type Receipt } from './commits';
import { atInfo } from './history';
import type {
  CursorPlan,
  ExplainResult,
  PlanNode,
  SparklesResult,
  Term,
  Timing,
} from './query-results';
import { parseInferencesHeader } from './reasoning';

export type QueryOptions = {
  onQueryId?: (id: string) => void;
  /** The id the read asks the server to use, before it is sent. It needs `onQueryId`. */
  onRequestId?: (id: string) => void;
  /** Ask the server to report the operators while the query runs (`lib/progress.ts`). */
  progress?: boolean;
  preview?: Preview;
  /** Repeated SPARQL protocol dataset selectors, in request order. */
  defaultGraphUris?: readonly string[];
  namedGraphUris?: readonly string[];
  /** Browser-side decoded response bound, enforced before JSON parsing. */
  maxResponseBytes?: number;
  send?: number;
  /**
   * How the server runs the query. `query` and `runStoredQuery` ask for `eager` unless
   * this names a mode, because most callers need an exact total. `server` sends no mode,
   * so the server's default applies, which is `auto`. The query page's table asks for
   * that and shows an unknown total when the server streamed the answer and stopped after
   * `send` rows. Its comparisons ask for `eager`, since they compare whole results.
   */
  execution?: 'auto' | 'streaming' | 'server';
  timeout?: number;
  /**
   * `reasoning=`: `false` reads the asserted data, `true` or `materialized` the
   * materialized inferences, and `demand` or `auto` derive at query time (spec F17).
   * Absent, the dataset's query-time default applies.
   */
  reasoning?: Reasoning;
  /** `reasoningProfile=` of a `demand` or `auto` query; absent, the dataset's profile. */
  reasoningProfile?: QueryTimeProfile;
  /** Ask what the answer was read from, which comes back as `meta.readReceipt`. */
  receipt?: boolean;
  /** Bypass the server's result cache. */
  nocache?: boolean;
  /**
   * `aggregate-errors=`: how MIN, MAX, AVG and GROUP_CONCAT treat errors. The UI's own
   * queries that want the least or greatest value present ask for `sparkles`.
   */
  aggregateErrors?: 'jena' | 'sparkles' | 'spec';
  /** Read a past state: `head`, `42`, `commit:42`, `time:<RFC 3339>`, `snapshot:NAME`. */
  at?: string;
  signal?: AbortSignal;
  /** Runs right before each request of the read is sent, as in `request`. */
  beforeSend?: () => void;
};

function queryParams(opts: QueryOptions): string {
  const p = new URLSearchParams();
  for (const iri of opts.defaultGraphUris ?? []) p.append('default-graph-uri', iri);
  for (const iri of opts.namedGraphUris ?? []) p.append('named-graph-uri', iri);
  if (opts.at) p.set('at', opts.at);
  if (opts.nocache) p.set('nocache', 'true');
  if (opts.receipt) p.set('receipt', 'true');
  if (opts.aggregateErrors) p.set('aggregate-errors', opts.aggregateErrors);
  if (opts.send != null) p.set('send', String(opts.send));
  if (opts.execution && opts.execution !== 'server') p.set('execution', opts.execution);
  if (opts.timeout != null) p.set('timeout', String(opts.timeout));
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  if (opts.reasoningProfile && (opts.reasoning === 'demand' || opts.reasoning === 'auto'))
    p.set('reasoningProfile', opts.reasoningProfile);
  const s = p.toString();
  return s ? `?${s}` : '';
}

/** The modes of query-time reasoning that `reasoning=` names besides `true` and `false`. */
export type ReasoningMode = 'materialized' | 'demand' | 'auto';
/** A `reasoning=` value. */
export type Reasoning = boolean | ReasoningMode;
/** The profiles a `demand` or `auto` query can name with `reasoningProfile=`. */
export type QueryTimeProfile = 'rdfs' | 'rdfs-simple' | 'owl-rl' | 'owl-ql';

/** What query-time reasoning derived, from the `Sparkles-Reasoning` header (spec F17 §2.3). */
export type Derivation = {
  mode: 'demand' | 'auto';
  derived: number;
  tables: number;
  cached: number;
};

/** Reads `Sparkles-Reasoning: demand; derived=48211; tables=3; cached=2`. */
export function parseReasoningHeader(v: string | null): Derivation | undefined {
  if (!v) return undefined;
  const [mode, ...params] = v.split(';').map((p) => p.trim());
  if (mode !== 'demand' && mode !== 'auto') return undefined;
  const num = (k: string) => {
    const p = params.find((x) => x.startsWith(`${k}=`));
    const n = p ? Number(p.slice(k.length + 1)) : NaN;
    return Number.isFinite(n) ? n : 0;
  };
  return { mode, derived: num('derived'), tables: num('tables'), cached: num('cached') };
}

/** Run a query and get the rich UI result format (rows + timing + plan). */
export async function query(
  ds: string,
  sparql: string,
  opts: QueryOptions = {},
): Promise<SparklesResult> {
  return (await queryWithReplay(ds, sparql, opts)).result;
}

export type QueryReplay = {
  commit: string;
  download: (
    accept: string,
    signal?: AbortSignal,
    progress?: (bytes: number) => void,
  ) => Promise<Blob>;
  compareOff: (preview: Preview, signal: AbortSignal) => Promise<SparklesResult>;
};

/** The server expands numeric selectors and renders instants in UTC to milliseconds. */
function canonicalSelector(selector: string): string {
  if (selector.startsWith('time:')) {
    const ms = Date.parse(selector.slice(5));
    if (Number.isFinite(ms)) return 'time:' + new Date(ms).toISOString();
  }
  return selector.replace(/^(?:commit:)?0*(\d+)$/, 'commit:$1');
}

/** Keep the actual POST body private to the run, outside the result, history and URLs. */
export async function queryWithReplay(
  ds: string,
  input:
    | string
    | {
        name: string;
        version?: number;
        digest?: string;
        /** Whose private query to run. Only an admin names another owner. */
        owner?: string;
        values: Record<string, string>;
      },
  opts: QueryOptions = {},
): Promise<{ result: SparklesResult; replay?: QueryReplay; identityConflict?: boolean }> {
  const stored = typeof input !== 'string';
  const path = stored
    ? `/api/v1/datasets/${enc(ds)}/stored-queries/${enc(input.name)}/run`
    : `/${enc(ds)}/sparql`;
  const contentType = stored ? 'application/x-www-form-urlencoded' : 'application/sparql-query';
  const payload = stored ? new URLSearchParams(input.values).toString() : input;
  // A saved read must stay read-only even on older servers. Writes reject
  // every explicit at selector, including head. Keep parameter values in POST.
  const requestedAt = opts.at || (stored ? 'head' : undefined);
  const params = queryParams({
    ...opts,
    at: requestedAt,
  });
  const expected = stored ? input.digest : undefined;
  const requestedVersion = stored ? input.version : undefined;
  const requestedSelector = requestedAt && canonicalSelector(requestedAt);
  const newRequestId = () =>
    opts.onQueryId && typeof globalThis.crypto?.randomUUID === 'function'
      ? crypto.randomUUID()
      : undefined;
  const post = (
    suffix: string,
    accept: string,
    signal?: AbortSignal,
    maxBytes?: number,
    definition = expected,
    requestId: string | undefined = newRequestId(),
    progress = false,
  ) =>
    request(
      path + suffix,
      {
        method: 'POST',
        headers: {
          'Content-Type': contentType,
          Accept: accept,
          ...(requestId ? { 'X-Request-Id': requestId } : {}),
          ...(progress ? { 'Sparkles-Progress': 'true' } : {}),
          ...(definition ? { 'Sparkles-Query-Digest': definition } : {}),
          ...(stored && input.owner ? { 'Sparkles-Query-Owner': input.owner } : {}),
        },
        body: payload,
        ...workspaceRead(signal),
        beforeSend: opts.beforeSend,
      },
      maxBytes,
    );
  const suffix =
    requestedVersion != null
      ? params + (params ? '&' : '?') + 'version=' + requestedVersion
      : params;
  const requestId = newRequestId();
  if (requestId) opts.onRequestId?.(requestId);
  const res = await post(
    suffix,
    SPARKLES_JSON,
    opts.signal,
    opts.maxResponseBytes ?? opts.preview?.bytes,
    expected,
    requestId,
    // without an id of the client's own, nobody can follow the query
    !!opts.progress && !!requestId,
  );
  const queryId = res.headers.get('Sparkles-Query-Id');
  if (queryId) opts.onQueryId?.(queryId);
  const body = (
    opts.preview
      ? await readPreview(res, {
          ...opts.preview,
          receiptRequested: opts.receipt,
          bytes: Math.min(opts.preview.bytes, opts.maxResponseBytes ?? Infinity),
        })
      : opts.maxResponseBytes == null
        ? await res.json()
        : JSON.parse(await boundedText(res, opts.maxResponseBytes))
  ) as SparklesResult;
  const inferences = parseInferencesHeader(res.headers.get('Sparkles-Inferences'));
  if (inferences) body.inferences = inferences;
  const derivation = parseReasoningHeader(res.headers.get('Sparkles-Reasoning'));
  if (derivation) body.derivation = derivation;
  const at = atInfo(res.headers);
  if (at) body.at = at;
  const result = normalizeResult(body);
  const scope = res.headers.get('Sparkles-Graph-Scope');
  if (scope) result.meta.graphScope ??= scope;
  if (res.headers.get('Sparkles-Describe-Truncated')?.toLowerCase() === 'true')
    result.meta.describeTruncated = true;
  const commit = res.headers.get('Sparkles-Commit');
  const dataset = res.headers.get('Sparkles-Dataset-Id');
  const branch = res.headers.get('Sparkles-Branch-Id');
  const selected = splitTarget(ds).branch;
  const branchName = res.headers.get('Sparkles-Branch');
  const version = res.headers.get('Sparkles-Query-Version');
  const digest = res.headers.get('Sparkles-Query-Digest');
  if (expected && digest !== expected)
    throw new Error('The saved query changed. Reopen it before running again.');
  if (requestedVersion != null && version != null && String(requestedVersion) !== version)
    throw new Error('The saved query version changed. Reopen it before running again.');
  // Missing replay headers are common on older servers. Only contradictory
  // evidence disqualifies the received rows from a comparison.
  const servingId = selected === MAIN ? dataset : branch;
  const servedCommit = commit == null ? result.meta.commit : Number(commit);
  const returnedSelector = at && canonicalSelector(at.selector);
  const selector = returnedSelector ?? requestedSelector;
  if (
    (commit != null && (!/^(0|[1-9]\d*)$/.test(commit) || !Number.isSafeInteger(servedCommit))) ||
    (requestedSelector && returnedSelector && requestedSelector !== returnedSelector) ||
    (selector?.startsWith('commit:') &&
      servedCommit != null &&
      selector !== `commit:${servedCommit}`) ||
    (result.meta.commit != null && result.meta.commit !== servedCommit) ||
    (scope != null && result.meta.graphScope !== scope) ||
    (selected === MAIN
      ? branch !== null || branchName !== null
      : (branchName != null && branchName !== selected) ||
        (branch != null && branch === dataset)) ||
    (servingId != null && result.meta.datasetId != null && result.meta.datasetId !== servingId)
  )
    return { result, identityConflict: true };
  if (
    res.status !== 200 ||
    !commit ||
    !dataset ||
    !scope ||
    (selected !== MAIN && (!branch || !branchName)) ||
    (stored && (!version || !/^\d+$/.test(version) || !digest))
  )
    return { result };

  const pinned = new URLSearchParams(params);
  pinned.delete('send');
  // the page shows the receipt of the run, not of its replays
  pinned.delete('receipt');
  pinned.set('at', `commit:${commit}`);
  if (stored && version) pinned.set('version', version);
  const replay = async (params: URLSearchParams, accept: string, signal?: AbortSignal) => {
    const response = await post(
      `?${params}`,
      accept,
      signal,
      RESULT_BYTES,
      stored ? (digest ?? undefined) : undefined,
    );
    const headers = response.headers;
    const replayAt = headers.get('Sparkles-At');
    if (
      response.status !== 200 ||
      (replayAt != null && canonicalSelector(replayAt) !== `commit:${commit}`) ||
      headers.get('Sparkles-Branch') !== branchName ||
      headers.get('Sparkles-Commit') !== commit ||
      headers.get('Sparkles-Dataset-Id') !== dataset ||
      headers.get('Sparkles-Branch-Id') !== branch ||
      headers.get('Sparkles-Graph-Scope') !== scope ||
      (stored &&
        (headers.get('Sparkles-Query-Version') !== version ||
          headers.get('Sparkles-Query-Digest') !== digest))
    ) {
      await response.body?.cancel().catch(() => {});
      throw new Error(
        'The server did not confirm the original dataset, branch, commit, graph scope and query version.',
      );
    }
    return response;
  };
  const graph = result.queryType === 'CONSTRUCT' || result.queryType === 'DESCRIBE';
  const download: QueryReplay['download'] = async (accept, signal, progress) => {
    if (graph && !downloadFormats(result).some((format) => format.accept === accept))
      throw new Error('Choose a dataset format to keep named graphs.');
    const response = await replay(pinned, accept, signal);
    if (graph && response.headers.get('Sparkles-Describe-Truncated')?.toLowerCase() === 'true') {
      await response.body?.cancel().catch(() => {});
      throw new Error('The server truncated the DESCRIBE result. No file was saved.');
    }
    const type = response.headers.get('Content-Type')?.split(';')[0].trim().toLowerCase();
    if (graph && type !== accept) {
      await response.body?.cancel().catch(() => {});
      throw new Error('The server did not return the requested graph format.');
    }
    return boundedDownload(response, undefined, progress);
  };
  const compareOff: QueryReplay['compareOff'] = async (preview, signal) => {
    const off = new URLSearchParams(pinned);
    off.set('send', String(preview.rows));
    off.set('reasoning', 'false');
    off.delete('reasoningProfile');
    const other = normalizeResult(
      await readPreview(await replay(off, SPARKLES_JSON, signal), preview),
    );
    if (other.meta.commit != null && other.meta.commit !== Number(commit))
      throw new Error('The comparison returned a different commit.');
    if (other.meta.datasetId != null && other.meta.datasetId !== (branch ?? dataset))
      throw new Error('The comparison returned a different dataset.');
    if (other.meta.graphScope != null && other.meta.graphScope !== scope)
      throw new Error('The comparison returned a different graph scope.');
    other.meta.commit = Number(commit);
    return other;
  };
  result.meta.commit ??= Number(commit);
  return { result, replay: { commit, download, compareOff } };
}

/** Run a query with an arbitrary Accept header and return the raw response body. */
export async function queryRaw(
  ds: string,
  sparql: string,
  accept: string,
  opts: QueryOptions = {},
): Promise<Blob> {
  const res = await request(`/${enc(ds)}/sparql${queryParams(opts)}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/sparql-query', Accept: accept },
    body: sparql,
    ...workspaceRead(opts.signal),
  });
  return res.blob();
}

/** Response of `/{ds}/update`: quad counts and server-side timing. */
export type UpdateResult = {
  inserted: number;
  deleted: number;
  operations: number;
  timing?: Timing;
  /** The commit the update produced (absent on servers that predate commits). */
  receipt?: Receipt;
};

/**
 * Run a SPARQL update. Asks for a commit receipt (`receipt=true`); servers that predate
 * receipts ignore the parameter.
 */
export function updateResponse(
  ds: string,
  sparql: string,
  signal?: AbortSignal,
): Promise<Response> {
  return request(`/${enc(ds)}/update?receipt=true`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/sparql-update',
      Accept: 'application/json',
    },
    body: sparql,
    signal,
  });
}

/** Run an update and read its counts and optional receipt. */
export async function update(
  ds: string,
  sparql: string,
  signal?: AbortSignal,
): Promise<UpdateResult | null> {
  const res = await updateResponse(ds, sparql, signal);
  // Fuseki answers with an HTML page; Sparkles with JSON counts.
  const text = await res.text();
  try {
    const body = JSON.parse(text);
    if (!body || typeof body.inserted !== 'number') return null;
    const receipt = receiptOf(body);
    return {
      inserted: body.inserted,
      deleted: body.deleted,
      operations: body.operations,
      timing: body.timing,
      ...(receipt ? { receipt } : {}),
    };
  } catch {
    return null;
  }
}

export function explain(
  ds: string,
  sparql: string,
  opts: { reasoning?: Reasoning; reasoningProfile?: QueryTimeProfile; signal?: AbortSignal } = {},
): Promise<ExplainResult> {
  const params = queryParams({
    reasoning: opts.reasoning,
    reasoningProfile: opts.reasoningProfile,
  });
  return json<ExplainResult>(`/api/v1/datasets/${enc(ds)}/sparql/plan${params}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({ query: sparql }).toString(),
    ...workspaceRead(opts.signal),
  });
}

/** Convenience: SELECT returning rows as objects keyed by variable name. */
export async function select(
  ds: string,
  sparql: string,
  opts: QueryOptions = {},
): Promise<Record<string, Term | undefined>[]> {
  return bindings(await query(ds, sparql, opts));
}

/** The rows of a table by variable name. */
export function bindings(r: SparklesResult): Record<string, Term | undefined>[] {
  const vars = r.vars ?? [];
  return (r.rows ?? []).map((row) =>
    Object.fromEntries(vars.map((v, i) => [v, row[i] ?? undefined])),
  );
}

export function isCursorPlan(p: PlanNode | CursorPlan): p is CursorPlan {
  return typeof (p as CursorPlan).operator === 'object' && (p as CursorPlan).operator !== null;
}

/**
 * Why this client cannot read the plan, or null when it can. It reads plan format 1, which
 * writes the id of every node, and format 2, which leaves them out and has each id derived
 * from the shape of the plan. A plan in any other format is not shown, as a newer format
 * could change what the members mean.
 */
export function planFormatProblem(p: PlanNode | CursorPlan): string | null {
  const f = p.planFormat;
  if (f === undefined || f === 1 || f === 2) return null;
  return `This plan is in format ${JSON.stringify(f)}, which this version of the UI cannot show. Update the UI to read it.`;
}

/**
 * A plan as `PlanView` reads it: a streamed `CursorPlan` becomes a `PlanNode` tree that
 * keeps `complete`, `materializes` and the reason, and every node gets its id.
 */
export function planOf(p: PlanNode | CursorPlan, id = '0'): PlanNode {
  const problem = planFormatProblem(p);
  if (problem) throw new Error(problem);
  if (isCursorPlan(p)) {
    const op = p.operator;
    return {
      ...op,
      columns: op.columns ?? [],
      sortedOn: op.sortedOn ?? [],
      id: p.id ?? op.id ?? id,
      complete: op.complete === false ? false : p.complete,
      materializes: p.materializes,
      reason: p.reason ?? null,
      children: p.children.map((c, i) => planOf(c, `${id}.${i}`)),
    };
  }
  return {
    ...p,
    columns: p.columns ?? [],
    sortedOn: p.sortedOn ?? [],
    id: p.id ?? id,
    children: (p.children ?? []).map((c, i) => planOf(c, `${id}.${i}`)),
  };
}

/**
 * Whether a result's total is unknown: the server streamed it and stopped after
 * `sentRows` rows, so there may be more. A streamed result that the row limit did not
 * reach is complete and has its total.
 */
export const totalUnknown = (meta: Pick<SparklesResult['meta'], 'totalRows' | 'status'>) =>
  meta.totalRows == null || meta.status === 'stopped';

export { resultLength };

export function normalizeResult(r: SparklesResult): SparklesResult {
  // Be lenient about variable names with a leading '?' and missing meta.
  if (r.vars) r.vars = r.vars.map((v) => v.replace(/^[?$]/, ''));
  // a streamed result's plan is read like an eager one
  // (a plan in a format this client does not know stays as it is, for `PlanView` to refuse)
  const plan = r.meta?.plan as PlanNode | CursorPlan | undefined;
  if (r.meta && plan && !planFormatProblem(plan)) r.meta.plan = planOf(plan);
  const sent = resultLength(r);
  r.meta ??= {
    totalRows: sent,
    sentRows: sent,
    timing: { parseMs: 0, planMs: 0, execMs: 0, serializeMs: 0, totalMs: 0 },
    plan: undefined as unknown as PlanNode,
  };
  return r;
}
