import { enc, request, json, jsonBody, workspaceRead, boundedText } from './client';
import type { SparklesResult } from './query-results';
import type { StoredParam } from './stored-queries';
import { pinned } from '../dashboards';

export type DashboardTarget = {
  refId: string;
  kind: 'sparql' | 'view' | 'storedQuery';
  name?: string;
  query?: string;
  dataset?: string;
  branch?: string;
  at?: string;
};
export type PanelKind =
  | 'stat'
  | 'timeseries'
  | 'bar'
  | 'table'
  | 'text'
  | 'gauge'
  | 'bargauge'
  | 'scatter'
  | 'histogram'
  | 'heatmap';
export type PanelOptions = {
  valueField?: string;
  timeField?: string;
  categoryField?: string;
  valueFields?: string[];
  content?: string;
  min?: number;
  max?: number;
  xField?: string;
  yField?: string;
  bucketCount?: number;
};
export type DashboardPanel = {
  id: string;
  title: string;
  kind: PanelKind;
  grid: { x: number; y: number; w: number; h: number };
  targets: DashboardTarget[];
  options?: PanelOptions;
  limits?: { maxRows?: number; timeoutMs?: number };
  thresholds?: { state: string; value: number; color?: string; label?: string }[];
  overrides?: {
    match: { field: string };
    displayName?: string;
    decimals?: number;
    unit?: string;
    color?: string;
  }[];
  transforms?: {
    kind: string;
    field?: string;
    fields?: string[];
    count?: number;
    descending?: boolean;
    left?: string;
    right?: string;
    operator?: string;
    alias?: string;
    aggregate?: string;
  }[];
};
export type DashboardTime = { from: string; to: string; at?: string; timezone?: string };
export type Dashboard = {
  version: 1;
  id: string;
  title: string;
  scope: 'server' | 'dataset';
  visibility?: 'server' | 'dataset' | 'private';
  defaultDataset?: string;
  defaultBranch?: string;
  time?: DashboardTime;
  refresh?: { mode: string; intervalSec?: number };
  panels: DashboardPanel[];
  parameters?: (StoredParam & {
    name: string;
    multi?: boolean;
    options?: string[];
    label?: string;
    hideInBar?: boolean;
  })[];
};
export type DashboardIndex = {
  dashboards: {
    id: string;
    title: string;
    version: number;
    writable: boolean;
    visibility: string;
    source: string;
  }[];
  canWrite: boolean;
  canCreatePrivate: boolean;
};
export const datasetRoot = (ds: string) => '/api/v1/datasets/' + enc(ds);
const root = (ds: string) => (ds ? datasetRoot(ds) : '/api/v1') + '/dashboards';
export const listDashboards = (ds: string, signal?: AbortSignal) =>
  json<DashboardIndex>(root(ds), { ...workspaceRead(signal), cache: 'no-store' });
export async function readDashboard(ds: string, id: string, signal?: AbortSignal) {
  const response = await request(root(ds) + '/' + enc(id), {
    ...workspaceRead(signal),
    cache: 'no-store',
  });
  return { doc: (await response.json()) as Dashboard, etag: response.headers.get('etag') };
}
export async function saveDashboard(
  ds: string,
  d: Dashboard,
  etag: string | null,
  message: string,
  signal: AbortSignal,
) {
  const response = await request(root(ds) + '/' + enc(d.id) + '?message=' + enc(message), {
    method: 'PUT',
    headers: {
      'Content-Type': 'application/json',
      ...(etag ? { 'If-Match': etag } : { 'If-None-Match': '*' }),
    },
    body: JSON.stringify(d),
    signal,
  });
  return response.headers.get('etag');
}
export const deleteDashboard = (ds: string, id: string, etag: string, signal: AbortSignal) =>
  request(root(ds) + '/' + enc(id), { method: 'DELETE', headers: { 'If-Match': etag }, signal });
export type DashboardBindings = {
  values: Record<string, unknown>;
  parameters: Record<string, unknown>;
};
export async function runDashboardTarget(
  ds: string,
  branch: string,
  target: DashboardTarget,
  bindings: DashboardBindings,
  limits: DashboardPanel['limits'],
  at: string | undefined,
  signal: AbortSignal,
) {
  const q = new URLSearchParams({ branch: target.branch || branch || 'main' });
  const state = pinned(target, at, bindings);
  if (state.at) q.set('at', state.at);
  const response = await request(datasetRoot(target.dataset || ds) + '/dashboard-query?' + q, {
    ...jsonBody({
      target,
      ...state.bindings,
      maxRows: limits?.maxRows,
      timeoutMs: limits?.timeoutMs,
    }),
    ...workspaceRead(signal),
  });
  return JSON.parse(await boundedText(response, 16 * 1024 * 1024)) as SparklesResult;
}
export type IncrementalDefinition = {
  query?: string;
  storedQuery?: string;
  mode?: 'table' | 'graph';
  branches?: string[];
  provenance?: string;
  maintenance?: string;
  onFailure?: string;
  memoryBytes?: number;
  keepCommits?: number;
  graph?: string;
  declassify?: boolean;
  principal?: string;
};
export type ViewStatus = {
  name: string;
  state: string;
  columns: string[];
  definition: IncrementalDefinition;
  rows?: number;
  stateBytes?: number;
  commit?: number;
  commits?: number;
  reason?: string;
  error?: string;
  outputGraph?: string;
  evaluation?: string;
  evaluationReason?: string;
};
export type IncrementalPlan = {
  operator: string;
  mode: string;
  vars: string[];
  detail?: string;
  children?: IncrementalPlan[];
};
export type Eligibility = {
  canManage: boolean;
  plan: IncrementalPlan;
  kind: string;
  evaluationReason?: string;
  poolRemainingBytes?: number;
};
export const explainView = (
  ds: string,
  branch: string,
  definition: IncrementalDefinition,
  name: string,
  signal: AbortSignal,
) =>
  json<Eligibility>(datasetRoot(ds) + '/view-explain?branch=' + enc(branch), {
    ...jsonBody({ ...definition, name: name || 'preview' }),
    ...workspaceRead(signal),
  });
export const putIncrementalView = (
  ds: string,
  name: string,
  definition: IncrementalDefinition,
  create: boolean,
  signal: AbortSignal,
) =>
  json<ViewStatus>(datasetRoot(ds) + '/views/' + enc(name), {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json', ...(create ? { 'If-None-Match': '*' } : {}) },
    body: JSON.stringify(definition),
    signal,
  });
