// The catalog and source routes of the C30 contract. The types come from the generated client
// types, so a change of docs/openapi.json that this page does not follow fails `pnpm check`.
// The import is type-only and leaves nothing in the bundle.

import type { components, operations } from '../../../js/client/src/openapi';
import { json, request, type Task } from './api';
import { auth } from './auth.svelte';

type Schemas = components['schemas'];
type Operations = operations;

export type Resource = Schemas['Resource'];
export type ResourceVersion = Schemas['ResourceVersion'];
export type ResourceVersionInput = Schemas['ResourceVersionInput'];
export type ResourceCreate = Schemas['ResourceCreate'];
export type ResourceUpdate = Schemas['ResourceUpdate'];
export type ResourceList = Schemas['ResourceList'];
export type ResourceUsage = Schemas['ResourceUsage'];
export type CatalogResourceSearchParams = Omit<
  NonNullable<Operations['listResources']['parameters']['query']>,
  'format'
>;
export type CatalogSourcesParams = NonNullable<
  Operations['listCatalogSources']['parameters']['query']
>;
export type SourceAction = Resource['access']['actions'][number];
export type SourceBinding = ResourceUsage['bindings'][number];
export type SourceSchedule = Schemas['SourceSchedule'];
export type SourceScheduleInput = Schemas['SourceScheduleInput'];
export type SourceProposal = Schemas['SourceProposal'];
export type SourceRecipe = Schemas['SourceRecipe'];
export type SourceLoadPlan = Schemas['SourceLoadPlan'];
export type SourceImportLock = Schemas['SourceImportLock'];
export type SourceProvenance = Schemas['SourceProvenance'];
export type SourceStorage = Schemas['SourceStorage'];
export type HarvestRequest = Schemas['SourceHarvestRequest'];
export type HarvestRegistryRequest = Extract<HarvestRequest, { registry: string }>;
export type HarvestDocumentRequest = Extract<HarvestRequest, { document: string }>;
export type HarvestKind = HarvestDocumentRequest['kind'];
export type HarvestPreview = Schemas['SourceHarvestPreview'];
export type HarvestCandidate = HarvestPreview['candidates'][number];
export type HarvestDistribution = HarvestCandidate['distributions'][number];
export type LicenseReport = Schemas['LicenseReport'];
export type SourceRegistry = Schemas['SourceRegistry'];
export type SourceRegistries = Schemas['SourceRegistries'];
export type SourceProbe = Schemas['SourceProbe'];
/** A task of a source operation, whose `detail` has the position of the transfer. */
export type SourceTask = Task & { detail?: Schemas['SourceTask']['detail'] };

const enc = encodeURIComponent;
const resource = (id: string) => `/api/v1/server/catalog/resources/${enc(id)}`;
function checkVersion(version: string) {
  // the browser would resolve the segment and send the request to another route
  if (version === '.' || version === '..')
    throw new Error(`A request cannot name the version ${version}.`);
}
function versionOf(id: string, version: string): string {
  checkVersion(version);
  return `${resource(id)}/versions/${enc(version)}`;
}

type BeforeSend = () => void;
type SourceOptions = Parameters<typeof json>[1];

/** A late refusal must not close the new caller's view of the catalog. */
export function sourceUnauthorized(signal?: AbortSignal | null) {
  const { tenure } = auth;
  return () => {
    if (!tenure.aborted && !signal?.aborted) return auth.unauthorized();
  };
}

function options(init?: SourceOptions) {
  return { onUnauthorized: sourceUnauthorized(init?.signal), ...init };
}

function send(
  beforeSend: BeforeSend | undefined,
  method: string,
  body?: unknown,
  headers: Record<string, string> = {},
  init?: SourceOptions,
): SourceOptions {
  const initHeaders =
    init?.headers && !(init.headers instanceof Headers) && !Array.isArray(init.headers)
      ? init.headers
      : {};
  return options(
    body === undefined
      ? { ...init, method, headers: { ...headers, ...initHeaders }, beforeSend }
      : {
          ...init,
          method,
          beforeSend,
          headers: { 'Content-Type': 'application/json', ...headers, ...initHeaders },
          body: JSON.stringify(body),
        },
  );
}

/**
 * Every resource that the caller may see. This is also the capability probe: a caller without
 * a catalog grant gets `404`.
 */
export const listResources = (init?: SourceOptions) =>
  json<ResourceList>('/api/v1/server/catalog/resources', options(init));

/**
 * Search and filter visible catalog resources on the server, with optional pagination.
 * `q`, `registry` and `license` are trimmed; empty filters are omitted.
 */
export function searchCatalogResources(
  params: CatalogResourceSearchParams = {},
  init?: SourceOptions,
) {
  const query = new URLSearchParams();
  const q = params.q?.trim();
  const registry = params.registry?.trim();
  const license = params.license?.trim();
  if (q) query.set('q', q);
  if (registry) query.set('registry', registry);
  if (license) query.set('license', license);
  if (params.limit !== undefined) query.set('limit', String(Math.max(0, Math.floor(params.limit))));
  if (params.offset !== undefined)
    query.set('offset', String(Math.max(0, Math.floor(params.offset))));
  const qs = query.toString();
  return json<ResourceList>(
    qs ? `/api/v1/server/catalog/resources?${qs}` : '/api/v1/server/catalog/resources',
    options(init),
  );
}

/** Lists visible catalog sources and, when `registries` is true, the names of the enabled registries. */
export function listCatalogSources(params: CatalogSourcesParams = {}, init?: SourceOptions) {
  const qs = params.registries ? '?registries=true' : '';
  return json<ResourceList>(`/api/v1/server/catalog/sources${qs}`, options(init));
}

/** One resource with the entity tag that an edit names. */
export async function readResource(
  id: string,
  init?: SourceOptions,
): Promise<{ resource: Resource; etag: string }> {
  const initHeaders =
    init?.headers && !(init.headers instanceof Headers) && !Array.isArray(init.headers)
      ? init.headers
      : {};
  const res = await request(
    resource(id),
    options({ ...init, headers: { Accept: 'application/json', ...initHeaders } }),
  );
  return { resource: (await res.json()) as Resource, etag: res.headers.get('ETag') ?? '' };
}

export const createResource = (body: ResourceCreate, beforeSend?: BeforeSend) =>
  json<Resource>('/api/v1/server/catalog/resources', send(beforeSend, 'POST', body));
export const updateResource = (
  id: string,
  body: ResourceUpdate,
  etag: string,
  beforeSend?: BeforeSend,
) => json<Resource>(resource(id), send(beforeSend, 'PUT', body, etag ? { 'If-Match': etag } : {}));
export const deleteResource = (id: string, beforeSend?: BeforeSend) =>
  json<void>(resource(id), send(beforeSend, 'DELETE'));

export const addVersion = (id: string, body: ResourceVersionInput, beforeSend?: BeforeSend) =>
  json<Resource>(`${resource(id)}/versions`, send(beforeSend, 'POST', body));
export const removeVersion = (id: string, version: string, beforeSend?: BeforeSend) =>
  json<void>(versionOf(id, version), send(beforeSend, 'DELETE'));
export const retireVersion = (id: string, version: string, beforeSend?: BeforeSend) =>
  json<Resource>(`${versionOf(id, version)}/retire`, send(beforeSend, 'POST'));

export const acceptTerms = (id: string, beforeSend?: BeforeSend) =>
  json<Resource>(`${resource(id)}/acceptance`, send(beforeSend, 'POST'));
export const withdrawTerms = (id: string, beforeSend?: BeforeSend) =>
  json<Resource>(`${resource(id)}/acceptance`, send(beforeSend, 'DELETE'));

export const resourceUsage = (id: string, init?: SourceOptions) =>
  json<ResourceUsage>(`${resource(id)}/usage`, options(init));
export const readSchedule = (id: string, init?: SourceOptions) =>
  json<SourceSchedule>(`${resource(id)}/schedule`, options(init));
export const writeSchedule = (id: string, body: SourceScheduleInput, beforeSend?: BeforeSend) =>
  json<SourceSchedule>(`${resource(id)}/schedule`, send(beforeSend, 'PUT', body));
export const licenseReport = (id: string, version: string, init?: SourceOptions) =>
  json<LicenseReport>(`${resource(id)}/license?version=${enc(version)}`, options(init));
export const noticePath = (id: string, version: string) =>
  `${resource(id)}/notice?version=${enc(version)}`;

// Operations that move bytes always run as tasks, so the page can show and cancel them.

export const checkSource = (id: string, beforeSend?: BeforeSend) =>
  json<SourceTask>(`${resource(id)}/check?async=true`, send(beforeSend, 'POST'));
export const fetchVersion = (id: string, version: string, beforeSend?: BeforeSend) =>
  json<SourceTask>(`${versionOf(id, version)}/fetch?async=true`, send(beforeSend, 'POST'));
/**
 * Download the files of a version that have no checksum, and record the checksums and sizes
 * that the server computed. Later loads are verified against them.
 */
export const pinVersion = (id: string, version: string, beforeSend?: BeforeSend) =>
  json<SourceTask>(`${versionOf(id, version)}/pin?async=true`, send(beforeSend, 'POST'));
export const promoteVersion = (
  id: string,
  version: string,
  target: { dataset: string; graph: string },
  beforeSend?: BeforeSend,
) =>
  json<SourceTask>(`${versionOf(id, version)}/mirror?async=true`, send(beforeSend, 'POST', target));
/**
 * A version with every import that it pins, directly or not. A record leaves out the imports
 * that are hidden from the caller, while this read is refused when there are any.
 */
export const importLock = (id: string, version: string, init?: SourceOptions) =>
  json<SourceImportLock>(`${versionOf(id, version)}/lock`, options(init));
export const installBundle = (id: string, version: string, ds: string, beforeSend?: BeforeSend) => {
  checkVersion(version);
  return json<SourceTask>(
    `/api/v1/datasets/${enc(ds)}/catalog/resources/${enc(id)}/versions/${enc(version)}/bundle?async=true`,
    send(beforeSend, 'POST'),
  );
};

export const planLoad = (recipe: SourceRecipe, beforeSend?: BeforeSend) =>
  json<SourceLoadPlan>('/api/v1/server/catalog/sources/plan', send(beforeSend, 'POST', recipe));
/** `ifMatch` names the head that the caller confirmed the replacement against. */
export const loadRecipe = (
  ds: string,
  recipe: SourceRecipe,
  ifMatch?: string,
  beforeSend?: BeforeSend,
) =>
  json<SourceTask>(
    `/api/v1/datasets/${enc(ds)}/catalog/load?async=true`,
    send(beforeSend, 'POST', recipe, ifMatch ? { 'If-Match': ifMatch } : {}),
  );
export const readManifest = (ds: string, commit: number, init?: SourceOptions) =>
  json<SourceProvenance>(`/api/v1/datasets/${enc(ds)}/catalog/manifests/${commit}`, options(init));
export const reloadManifest = (ds: string, commit: number, beforeSend?: BeforeSend) =>
  json<SourceTask>(
    `/api/v1/datasets/${enc(ds)}/catalog/manifests/${commit}/reload?async=true`,
    send(beforeSend, 'POST'),
  );

export const harvest = (
  kind: HarvestKind,
  document: string,
  beforeSend?: BeforeSend,
  filter?: Pick<HarvestDocumentRequest, 'query' | 'limit' | 'offset'>,
  init?: SourceOptions,
) => {
  const query = filter?.query?.trim();
  const body: HarvestDocumentRequest = {
    kind,
    document,
    ...(query ? { query } : {}),
    ...(filter?.limit !== undefined ? { limit: Math.max(0, Math.floor(filter.limit)) } : {}),
    ...(filter?.offset !== undefined ? { offset: Math.max(0, Math.floor(filter.offset)) } : {}),
  };
  return json<HarvestPreview>(
    '/api/v1/server/catalog/sources/harvest',
    send(beforeSend, 'POST', body, {}, init),
  );
};

/** The built-in and configured registries. Only an administrator sees their endpoints. */
export const listRegistries = (init?: SourceOptions) =>
  json<SourceRegistries>('/api/v1/server/catalog/registries', options(init));

/** Ask the origins of `urls` for the sizes of the files. Nothing is stored. */
export const probeSizes = (urls: string[], beforeSend?: BeforeSend) =>
  json<SourceProbe>('/api/v1/server/catalog/sources/probe', send(beforeSend, 'POST', { urls }));

/** Preview fetchable candidates from a registry. */
export function harvestCatalogRegistry(
  req: HarvestRegistryRequest,
  beforeSend?: BeforeSend,
  init?: SourceOptions,
) {
  const query = req.query?.trim();
  const body: HarvestRegistryRequest = {
    registry: req.registry,
    ...(query ? { query } : {}),
    ...(req.limit !== undefined ? { limit: Math.max(0, Math.floor(req.limit)) } : {}),
    ...(req.offset !== undefined ? { offset: Math.max(0, Math.floor(req.offset)) } : {}),
  };
  return json<HarvestPreview>(
    '/api/v1/server/catalog/sources/harvest',
    send(beforeSend, 'POST', body, {}, init),
  );
}

/** The totals of the source store, for server administrators. */
export const sourceStorage = (init?: SourceOptions) =>
  json<SourceStorage>('/api/v1/server/catalog/sources/storage', options(init));
