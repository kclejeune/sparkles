import type { PollRetry } from '../poll';
import { enc, json, jsonBody } from './client';

export type GuardStatusName = 'passed' | 'warned' | 'rejected' | 'skipped' | 'bypassed';

/** One validated write (`lastCheck`, `recentRejections`). */
export type ValidationCheck = {
  time: string;
  kind: string;
  status: GuardStatusName;
  strategy: 'full' | 'incremental' | 'none';
  blocking: number;
  /** grandfather mode: the blocking results the write introduced */
  introduced?: number;
  total: number;
  focusNodes?: number;
  /** why the write, or some shape, was validated in full */
  fallback?: string;
  millis: number;
  /** the first result: a SHACL result or a ShEx result-map entry, as JSON */
  first?: Record<string, unknown>;
};

/** The validation state of the head (`null` conforms: unknown). */
export type ValidationBaseline = {
  commit: number;
  conforms: boolean | null;
  blocking: number;
  total: number;
  bySeverity: { violation: number; warning: number; info: number };
  millis: number;
};

export type WriteValidationStatus = {
  mode: 'reject' | 'warn' | 'off';
  shapeCount: number;
  /** ShEx: the associations of the shape map at the last validation */
  associations?: number | null;
  baseline: ValidationBaseline | null;
  lastFullMillis: number | null;
  counters: Record<GuardStatusName, number>;
  warnings: string[];
  /** SHACL: how shapes are validated on a write */
  incremental?: {
    localShapes: number;
    fullShapes: { shape: string; reason: string }[];
  };
  lastCheck?: ValidationCheck | null;
  recentRejections?: ValidationCheck[];
};

export type ValidationSource = {
  graphs?: string[];
  file?: string;
  inline?: string;
  format?: string;
  source?: string;
  sha256?: string;
  copySha256?: string;
  base?: string;
  prefixes?: Record<string, string>;
};

export type ValidationConfig = {
  language?: 'shacl' | 'shex';
  format?: number;
  mode: 'reject' | 'warn' | 'off';
  threshold?: 'violation' | 'warning' | 'info';
  baseline?: 'strict' | 'grandfather';
  includeInferences?: boolean;
  dataGraph?: string | string[];
  shapes?: ValidationSource;
  schema?: ValidationSource;
  shapeMap?: string | Record<string, unknown>[];
  timeoutSeconds?: number;
  reportLimit?: number;
  /** `false` keeps no quality record. */
  record?: boolean;
  updated?: string;
};

export type SingleWriteValidation = {
  language: 'shacl' | 'shex';
  config: ValidationConfig;
  /** Whether the server serves the union of the graphs as the default graph */
  unionDefaultGraph?: boolean;
  status: WriteValidationStatus;
};

export type CombinedWriteValidation = {
  language: 'combined';
  config: { format: 4; guards: ValidationConfig[] };
  unionDefaultGraph?: boolean;
  status: { guards: { language: 'shacl' | 'shex'; status: WriteValidationStatus }[] };
};

export type WriteValidation = SingleWriteValidation | CombinedWriteValidation;

/** Replace the guard configuration after validating it against the head. */
export const setWriteValidation = (
  ds: string,
  config: ValidationConfig | CombinedWriteValidation['config'],
) =>
  json<WriteValidation>(`/api/v1/datasets/${enc(ds)}/settings/validation`, {
    ...jsonBody(config),
    method: 'PUT',
  });

/** Disable write-time validation. */
export const removeWriteValidation = (ds: string) =>
  json<unknown>(`/api/v1/datasets/${enc(ds)}/settings/validation`, { method: 'DELETE' });

/**
 * `GET /api/v1/datasets/{ds}/settings/validation`: the dataset's write-time validation and its status, or null
 * when validation is off.
 */
export async function writeValidation(
  ds: string,
  signal?: AbortSignal,
  retry?: PollRetry,
): Promise<WriteValidation | null> {
  const body = await json<WriteValidation | { config: null }>(
    `/api/v1/datasets/${enc(ds)}/settings/validation`,
    {
      signal,
      retry,
      cache: 'no-store',
    },
  );
  return body && body.config ? (body as WriteValidation) : null;
}
