// Typed client for the Sparkles HTTP API (see docs/API.md — the source of truth).
export * from './api/server-status';
export * from './api/datasets';
export {
  type BudgetKind,
  type Budget,
  ApiError,
  routeMissing,
  budgetHint,
  SPARKLES_JSON,
  setAuthHooks,
  workspaceRead,
  request,
  boundedText,
  json,
} from './api/client';
export * from './api/tasks';
export * from './api/query-results';
export * from './api/reasoning';
export * from './api/formatting';
export * from './api/schema';
export * from './api/sparql';
export * from './api/shacl';
export * from './api/shex';
export * from './api/upload';
export * from './api/clone';
export * from './api/commits';
export * from './api/branches';
export * from './api/spatial';
export * from './api/text';
export * from './api/vector';
export * from './api/history';
export * from './api/validation';
export * from './api/quality';
export * from './api/drafts';
export * from './api/profiles';
export * from './api/graph';
export * from './api/facets';
export * from './api/stored-queries';
export * from './api/dashboards';
