// The requests of the GraphQL page (docs/specs/C03-graphql/SPEC.md, section 10): running a
// document, previewing a mutation, and the configuration with its versions and drafts.
import { ApiError, json, request } from './api';
import { responseErrors, type GraphqlConfig, type GraphqlError } from './graphql';
import { revisionTag, type Revision } from './reviewed-revision';
import { isAbort } from './supersede';
import { acceptPreview, previewAnswer, type WritePreview } from './validation-overlay';
import { PREVIEW_LIST, type PreviewExtra } from './write-preview';

const enc = encodeURIComponent;

export type GraphqlRequest = {
  query: string;
  operationName?: string;
  variables?: Record<string, unknown>;
};

/** One fetch group of a request, as `explain=true` reports it. */
export type FetchGroup = {
  group: number;
  path: string;
  parent?: number | null;
  kind: string;
  sparql: string;
  rows?: number;
  ms?: number;
  skipped?: boolean;
};

/** The commit receipt of a mutation. The counts are left out for a caller of some graphs. */
export type GraphqlReceipt = {
  dataset?: string;
  branch?: string;
  commit: { seq: number; inserted?: number; deleted?: number };
  validation?: { status?: string } | null;
};

export type GraphqlAnswer = {
  status: number;
  /** The whole response. */
  body: unknown;
  data: unknown;
  errors: GraphqlError[];
  /** The commit the answer was read at. */
  commit: number | null;
  /** The commit a mutation made. It can come with errors, when only the reads after it failed. */
  receipt: GraphqlReceipt | null;
  plan: FetchGroup[] | null;
  timing: Record<string, number> | null;
  /** The time until the whole response arrived. */
  ms: number;
};

export type RunOptions = {
  /** `reasoning=`: the inferences read, or nothing for the default. */
  reasoning?: boolean;
  /** Report the SPARQL query of each fetch group. */
  explain?: boolean;
  /** The head a mutation needs, from its preview. */
  revision?: Revision;
  signal?: AbortSignal;
};

function answerOf(status: number, body: unknown, ms: number): GraphqlAnswer {
  const b = (body ?? {}) as {
    data?: unknown;
    extensions?: {
      sparkles?: {
        commit?: number;
        receipt?: GraphqlReceipt;
        plan?: FetchGroup[];
        timing?: Record<string, number>;
      };
    };
  };
  const s = b.extensions?.sparkles;
  return {
    status,
    body,
    data: b.data,
    errors: responseErrors(body),
    commit: s?.receipt?.commit?.seq ?? s?.commit ?? null,
    receipt: s?.receipt ?? null,
    plan: Array.isArray(s?.plan) ? s.plan : null,
    timing: s?.timing ?? null,
    ms,
  };
}

/** Whether a gateway sent the status, which leaves open what the server did. */
export const isGatewayStatus = (status: number) => status === 502 || status === 504;

/**
 * Run a document. A request the server refuses with GraphQL errors is an answer too, with
 * its status, so the page shows where they are. Any other failure is thrown, and so is a
 * gateway's, whatever its body: its errors do not say that nothing was committed.
 */
export async function runGraphql(
  target: string,
  req: GraphqlRequest,
  { reasoning, explain, revision, signal }: RunOptions = {},
): Promise<GraphqlAnswer> {
  const p = new URLSearchParams();
  if (reasoning !== undefined) p.set('reasoning', String(reasoning));
  if (explain) p.set('explain', 'true');
  const started = performance.now();
  try {
    const res = await request(`/api/v1/datasets/${enc(target)}/graphql${p.size ? `?${p}` : ''}`, {
      method: 'POST',
      // a mutation is never repeated at another address
      redirect: 'error',
      headers: {
        'Content-Type': 'application/json',
        Accept: 'application/graphql-response+json, application/json;q=0.9',
        ...(revision ? { 'If-Match': revisionTag(revision) } : {}),
      },
      body: JSON.stringify(req),
      signal,
    });
    // a reply that breaks off keeps its status, which says that the server accepted the request
    const text = await res.text().catch((e: unknown) => {
      if (isAbort(e)) throw e;
      throw new ApiError(res.status, 'The response broke off', { detail: String(e) });
    });
    const ms = performance.now() - started;
    let body: unknown;
    try {
      body = JSON.parse(text);
    } catch {
      throw new ApiError(res.status, 'Server returned invalid JSON', {
        detail: text.slice(0, 300),
      });
    }
    if (!body || typeof body !== 'object' || !('data' in body || 'errors' in body))
      throw new ApiError(res.status, 'Server returned no GraphQL response', {
        detail: text.slice(0, 300),
      });
    return answerOf(res.status, body, ms);
  } catch (e) {
    if (
      e instanceof ApiError &&
      !isGatewayStatus(e.status) &&
      Array.isArray(e.body?.errors) &&
      e.body.error === undefined
    )
      return answerOf(e.status, e.body, performance.now() - started);
    throw e;
  }
}

/** Run a mutation up to its commit on the reviewed head, and report what it would change. */
export async function previewMutation(
  target: string,
  req: GraphqlRequest,
  expected: Revision,
  {
    changes = PREVIEW_LIST,
    entailments,
    profile,
    reasoning,
    signal,
  }: PreviewExtra & Pick<RunOptions, 'reasoning'> = {},
): Promise<{ report: WritePreview; canApply: boolean }> {
  const p = new URLSearchParams({ dryRun: 'true', changes: String(changes) });
  // the mutation finds its nodes and links in what it reads, so the commit reads the same
  if (reasoning !== undefined) p.set('reasoning', String(reasoning));
  if (entailments) p.set('entailments', 'true');
  if (entailments && profile) p.set('profile', profile);
  const answer = await previewAnswer(() =>
    request(`/api/v1/datasets/${enc(target)}/graphql?${p}`, {
      method: 'POST',
      redirect: 'error',
      headers: {
        'Content-Type': 'application/json',
        Accept: 'application/json',
        'Sparkles-Dry-Run': 'true',
        'If-Match': revisionTag(expected),
      },
      body: JSON.stringify(req),
      signal,
    }),
  );
  // a mutation refused before its commit, such as one of a missing node, has no preview
  const [error] = responseErrors(answer.body);
  if (error && (answer.body as { dryRun?: unknown }).dryRun !== true)
    throw new ApiError(answer.status, error.message, { code: error.code });
  const report = acceptPreview(target, expected, answer, changes, false);
  return { report, canApply: report.outcome === 'commit' };
}

// --- the configuration --------------------------------------------------------------------

export type ConfigVersion = {
  version: number;
  parent?: number | null;
  created: string;
  author?: string | null;
  message?: string | null;
  datasetCommit?: number | null;
  digest?: string;
};
export type StoredConfig = ConfigVersion & { dataset: string; config: GraphqlConfig };
export type SavedConfig = StoredConfig & { changed: boolean; warnings: string[] };

const absent = (e: unknown) => {
  if (e instanceof ApiError && e.status === 404) return null;
  throw e;
};

/** The API schema as SDL, or null when none is installed. */
export const graphqlSchema = (target: string, signal?: AbortSignal): Promise<string | null> =>
  request(`/api/v1/datasets/${enc(target)}/graphql/schema`, {
    headers: { Accept: 'text/plain' },
    cache: 'no-store',
    signal,
  })
    .then((r) => r.text())
    .catch(absent);

/** The configuration, or a kept version of it. Null when there is none. */
export const graphqlConfig = (
  target: string,
  version?: number,
  signal?: AbortSignal,
): Promise<StoredConfig | null> =>
  json<StoredConfig>(
    `/api/v1/datasets/${enc(target)}/graphql/config${version ? `?version=${version}` : ''}`,
    {
      signal,
      cache: 'no-store',
    },
  ).catch(absent);

export const graphqlVersions = (target: string, signal?: AbortSignal) =>
  json<{ versions: ConfigVersion[] }>(`/api/v1/datasets/${enc(target)}/graphql/config/versions`, {
    signal,
    cache: 'no-store',
  }).then((r) => r.versions);

/** Install a configuration over version `base`, or as the first one when `base` is null. */
export const putGraphqlConfig = (
  target: string,
  config: GraphqlConfig,
  base: number | null,
  message?: string,
) =>
  json<SavedConfig>(`/api/v1/datasets/${enc(target)}/graphql/config`, {
    method: 'PUT',
    headers: {
      'Content-Type': 'application/json',
      ...(base === null ? { 'If-None-Match': '*' } : { 'If-Match': `"v${base}"` }),
    },
    body: JSON.stringify({ config, ...(message?.trim() ? { message: message.trim() } : {}) }),
  });

/** Remove the configuration and its versions, while `version` is the installed one. */
export const deleteGraphqlConfig = (target: string, version: number) =>
  request(`/api/v1/datasets/${enc(target)}/graphql/config`, {
    method: 'DELETE',
    headers: { 'If-Match': `"v${version}"` },
  }).then(() => undefined);

export type SchemaDraft = {
  source: string;
  sdl: string;
  /** The shapes and properties the draft left out, and why. */
  skipped?: string[];
  commit?: number;
};

/** What a draft reads. The shapes graph belongs to `shapes`, and the rest to `observed`. */
export type DraftOptions = {
  /** The named graph of the shapes, instead of the write guard's shapes. */
  shapesGraph?: string;
  /** `default`, `union` or a graph IRI. */
  graph?: string;
  /** Count the materialized inferences as data. */
  reasoning?: boolean;
  classes?: string[];
  minInstances?: number;
  support?: number;
};

/** Draft a mapping schema from SHACL shapes or from the data. Nothing is saved. */
export const draftGraphqlSchema = (
  target: string,
  source: 'shapes' | 'observed',
  o: DraftOptions = {},
  signal?: AbortSignal,
) => {
  const p = new URLSearchParams({ source, format: 'json' });
  if (source === 'shapes') {
    if (o.shapesGraph) p.set('shapesGraph', o.shapesGraph);
  } else {
    if (o.graph) p.set('graph', o.graph);
    if (o.reasoning) p.set('reasoning', 'true');
    for (const c of o.classes ?? []) p.append('class', c);
    if (o.minInstances !== undefined) p.set('minInstances', String(o.minInstances));
    if (o.support !== undefined) p.set('support', String(o.support));
  }
  return json<SchemaDraft>(`/api/v1/datasets/${enc(target)}/graphql/config/draft?${p}`, { signal });
};
