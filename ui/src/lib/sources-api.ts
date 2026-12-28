// The catalog and source routes of the C30 contract. The types come from the generated client
// types, so a change of docs/openapi.json that this page does not follow fails `pnpm check`.
// The import is type-only and leaves nothing in the bundle.

import type { components } from '../../../js/client/src/openapi';
import { json, request, type Task } from './api';
import { auth } from './auth.svelte';

type Schemas = components['schemas'];

export type Resource = Schemas['Resource'];
export type ResourceVersion = Schemas['ResourceVersion'];
export type ResourceVersionInput = Schemas['ResourceVersionInput'];
export type ResourceCreate = Schemas['ResourceCreate'];
export type ResourceUpdate = Schemas['ResourceUpdate'];
export type ResourceList = Schemas['ResourceList'];
export type ResourceUsage = Schemas['ResourceUsage'];
export type SourceAction = Resource['access']['actions'][number];
export type SourceBinding = ResourceUsage['bindings'][number];
export type SourceFile = ResourceUsage['versions'][number]['files'][number];
export type SourceSchedule = Schemas['SourceSchedule'];
export type SourceScheduleInput = Schemas['SourceScheduleInput'];
export type SourceProposal = Schemas['SourceProposal'];
export type SourceRecipe = Schemas['SourceRecipe'];
export type SourceLoadPlan = Schemas['SourceLoadPlan'];
export type SourceImportLock = Schemas['SourceImportLock'];
export type SourceProvenance = Schemas['SourceProvenance'];
export type SourceStorage = Schemas['SourceStorage'];
export type HarvestKind = Extract<Schemas['SourceHarvestRequest'], { document: string }>['kind'];
export type HarvestPreview = Schemas['SourceHarvestPreview'];
export type LicenseReport = Schemas['LicenseReport'];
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
): SourceOptions {
  return options(
    body === undefined
      ? { method, headers, beforeSend }
      : {
          method,
          beforeSend,
          headers: { 'Content-Type': 'application/json', ...headers },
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

/** One resource with the entity tag that an edit names. */
export async function readResource(id: string): Promise<{ resource: Resource; etag: string }> {
  const res = await request(resource(id), options({ headers: { Accept: 'application/json' } }));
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

export const harvest = (kind: HarvestKind, document: string, beforeSend?: BeforeSend) =>
  json<HarvestPreview>(
    '/api/v1/server/catalog/sources/harvest',
    send(beforeSend, 'POST', { kind, document }),
  );

/** The totals of the source store, for server administrators. */
export const sourceStorage = (init?: SourceOptions) =>
  json<SourceStorage>('/api/v1/server/catalog/sources/storage', options(init));
