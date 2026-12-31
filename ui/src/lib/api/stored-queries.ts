import { enc, json, request, workspaceRead } from './client';
import type { QueryType, SparklesResult } from './query-results';
import { queryWithReplay, type QueryOptions } from './sparql';

export type StoredParamType =
  | 'iri'
  | 'string'
  | 'integer'
  | 'decimal'
  | 'double'
  | 'boolean'
  | 'date'
  | 'dateTime'
  | 'literal'
  | 'term';

export type StoredParam = {
  type: StoredParamType;
  description?: string;
  default?: string | number | boolean;
  required?: boolean;
  datatype?: string;
  language?: string;
  enum?: (string | number | boolean)[];
};

/** The definition a client stores (`PUT /api/v1/datasets/{ds}/stored-queries/{name}`). */
export type StoredDefinition = {
  query: string;
  description?: string;
  parameters?: Record<string, StoredParam>;
  results?: string;
  mcp?: boolean;
  /** Example questions the query answers (C17), at most 20. */
  questions?: string[];
};

export type StoredVersion = {
  version: number;
  parent?: number;
  created: string;
  author?: string;
  message?: string;
  datasetCommit?: number;
  digest: string;
};

/** A stored query as `GET /api/v1/datasets/{ds}/stored-queries/{name}` answers (listings leave out `query`). */
export type StoredQuery = Omit<StoredDefinition, 'query'> & {
  query?: string;
  name: string;
  kind?: QueryType | 'UPDATE';
  mcp: boolean;
  version: StoredVersion;
  /** `dataset` (the default) for every reader, `private` for its owner and the admins. */
  visibility?: 'dataset' | 'private';
  /** The owner of a private definition, such as `user:bob`. */
  owner?: string;
};

export type StoredQueryCatalog = {
  queries: StoredQuery[];
  /** Why the server could not read its catalog. It then lists no queries. */
  warning?: string;
};

export async function storedQueryCatalog(
  ds: string,
  signal?: AbortSignal,
  beforeSend?: () => void,
): Promise<StoredQueryCatalog> {
  const body = await json<StoredQueryCatalog>(`/api/v1/datasets/${enc(ds)}/stored-queries`, {
    ...workspaceRead(signal),
    beforeSend,
    cache: 'no-store',
  });
  return { queries: body?.queries ?? [], warning: body?.warning };
}

export const storedQueries = async (ds: string, signal?: AbortSignal, beforeSend?: () => void) =>
  (await storedQueryCatalog(ds, signal, beforeSend)).queries;

/** A definition with its text: the latest version, or an older one while it is kept. */
export const storedQuery = (
  ds: string,
  name: string,
  opts: { version?: number; signal?: AbortSignal; beforeSend?: () => void } = {},
) =>
  json<StoredQuery>(
    `/api/v1/datasets/${enc(ds)}/stored-queries/${enc(name)}${opts.version == null ? '' : `?version=${opts.version}`}`,
    { ...workspaceRead(opts.signal), beforeSend: opts.beforeSend, cache: 'no-store' },
  );

export const putStoredQuery = (ds: string, name: string, def: StoredDefinition) =>
  json<StoredQuery & { changed: boolean }>(
    `/api/v1/datasets/${enc(ds)}/stored-queries/${enc(name)}`,
    {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(def),
    },
  );

export async function deleteStoredQuery(ds: string, name: string): Promise<void> {
  await request(`/api/v1/datasets/${enc(ds)}/stored-queries/${enc(name)}`, { method: 'DELETE' });
}

/**
 * Run a stored query with parameter values (a form body) and get the rich UI result
 * format, as `query` does.
 */
export async function runStoredQuery(
  ds: string,
  name: string,
  values: Record<string, string>,
  opts: QueryOptions = {},
): Promise<SparklesResult> {
  return (await queryWithReplay(ds, { name, values }, opts)).result;
}
