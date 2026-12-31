import type { PollRetry } from '../poll';
import { enc, json, jsonBody } from './client';
import type { ShaclResult } from './shacl';
import type { ShexResult } from './shex';
import type { Task } from './tasks';
import type { WriteValidation } from './validation';

/** What results are grouped by. An empty path asks for the results without one. */
export type ValidationGroup = { shape: string; component: string; path?: string | null };
type SeverityCounts = { violation: number; warning: number; info: number };
type GroupCount = { group: number; count: number };
type CommitFacts = { time?: string; kind?: string; author?: string; message?: string };

/** A recorded commit, or a gap. `group` is a position in the timeline's `groups`. */
export type ValidationTimelineEntry = CommitFacts & {
  commit: number;
  conforms?: boolean;
  strategy?: 'full' | 'incremental';
  bySeverity?: SeverityCounts;
  byGroup?: GroupCount[];
  introducedCount?: number | null;
  resolvedCount?: number | null;
  introducedByGroup?: GroupCount[];
  truncated?: boolean;
  /** The recorded commit this one is compared with. */
  base?: number;
  /** The last commit observed before this one, when the one before was not. */
  after?: number;
  start?: boolean;
  reconfigured?: boolean;
  backfilled?: boolean;
  /** Commits before this one were not recorded. */
  missedBefore?: boolean;
  gap?: 'bypassed' | 'unrecorded';
};

export type ValidationTimeline = {
  dataset: string;
  language: 'shacl' | 'shex';
  head: number;
  /** The record has the results of the head. */
  current: boolean;
  /** Differs after every change of the record. */
  revision: string;
  /** The first recorded or backfilled commit, whatever the range. */
  firstCommit: number | null;
  /** Where the record of the validated writes begins. */
  recordedFrom: number | null;
  /** The range has earlier entries. */
  more: boolean;
  groups: ValidationGroup[];
  entries: ValidationTimelineEntry[];
};

export type RecordedGroup = ValidationGroup & {
  count: number;
  severity?: string | null;
  /** `after` as in {@link RecordedResult}'s `introducedAfter`. A commit can have an entry for each. */
  introducedIn: (CommitFacts & { commit: number; count: number; after?: number })[];
  introducedInOthers?: number;
  /** Results older than the record. */
  older: number | null;
};

export type RecordedResult = {
  key: string;
  /** Above 1, `result` is one of results that can differ in what the key leaves out. */
  count: number;
  introducedIn: number | null;
  /** The last commit observed without the result, when it is not the one before `introducedIn`. */
  introducedAfter?: number;
  /** Some of the equal results were resolved, and `result` can be one of those. */
  stale?: boolean;
  /** A SHACL result or a ShEx result-map entry, by the record's language. */
  result: ShaclResult | ShexResult;
};

export type ValidationResults = {
  dataset: string;
  language: 'shacl' | 'shex';
  head: number;
  commit: number;
  validated: number;
  origin: number;
  conforms: boolean;
  bySeverity: SeverityCounts;
  /** The state has too many results to follow one by one. */
  truncated: boolean;
  groups: RecordedGroup[];
  total?: number;
  results?: RecordedResult[];
};

export type IntroducedResult = CommitFacts & {
  key: string;
  commit: number | null;
  after?: number | null;
  exact: boolean;
  source: 'record' | 'search' | null;
};

export type IntroducedResults = {
  head: number;
  validations: number;
  /** The group has more older results than one search looks for. */
  more: boolean;
  results: IntroducedResult[];
};

type RecordLanguage = 'shacl' | 'shex' | undefined;

/** `GET /api/v1/datasets/{ds}/validation/timeline`: the latest `limit` recorded commits, oldest first. */
export function validationTimeline(
  ds: string,
  opts: { limit?: number; language?: RecordLanguage; signal?: AbortSignal; retry?: PollRetry } = {},
) {
  const p = new URLSearchParams();
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.language) p.set('language', opts.language);
  const qs = p.toString();
  return json<ValidationTimeline>(
    `/api/v1/datasets/${enc(ds)}/validation/timeline${qs ? `?${qs}` : ''}`,
    {
      signal: opts.signal,
      retry: opts.retry,
      cache: 'no-store',
    },
  );
}

/** `GET /api/v1/datasets/{ds}/validation/results`: the recorded results by group, or one group's results. */
export function validationResults(
  ds: string,
  opts: {
    at?: string;
    group?: ValidationGroup;
    limit?: number;
    language?: RecordLanguage;
    signal?: AbortSignal;
  } = {},
) {
  const p = new URLSearchParams();
  if (opts.at) p.set('at', opts.at);
  if (opts.language) p.set('language', opts.language);
  if (opts.group) {
    p.set('shape', opts.group.shape);
    p.set('component', opts.group.component);
    p.set('path', opts.group.path ?? '');
  }
  if (opts.limit != null) p.set('limit', String(opts.limit));
  const qs = p.toString();
  return json<ValidationResults>(
    `/api/v1/datasets/${enc(ds)}/validation/results${qs ? `?${qs}` : ''}`,
    {
      signal: opts.signal,
      cache: 'no-store',
    },
  );
}

/** Validate the readable commits before the record, as a task. */
export const backfillValidation = (
  ds: string,
  body: { every?: number; language?: RecordLanguage } = {},
) => json<Task>(`/api/v1/datasets/${enc(ds)}/validation/backfill`, jsonBody(body));

/** Search for the commits that introduced a group's older results. A long search is a task. */
export const findIntroduced = (
  ds: string,
  body: { group: ValidationGroup; language?: RecordLanguage },
  signal?: AbortSignal,
) =>
  json<IntroducedResults | Task>(`/api/v1/datasets/${enc(ds)}/validation/introduced`, {
    ...jsonBody(body),
    signal,
  });

/**
 * `GET /api/v1/datasets/{ds}/settings/validation` with the server's union-default flag, which the answer carries
 * with a configuration and without one.
 */
export async function writeValidationState(
  ds: string,
  signal?: AbortSignal,
): Promise<{ validation: WriteValidation | null; unionDefaultGraph: boolean }> {
  const body = await json<(WriteValidation | { config: null }) & { unionDefaultGraph?: boolean }>(
    `/api/v1/datasets/${enc(ds)}/settings/validation`,
    { signal, cache: 'no-store' },
  );
  return {
    validation: body && body.config ? (body as WriteValidation) : null,
    unionDefaultGraph: !!body?.unionDefaultGraph,
  };
}

/**
 * `PUT /api/v1/datasets/{ds}/settings/validation` in warn mode with inline shapes (SHACL Turtle) or an inline ShEx
 * schema and its shape map. It replaces any configuration the dataset has; needs admin.
 */
export function installWarnGuard(
  ds: string,
  g: { language: 'shacl'; shapes: string } | { language: 'shex'; schema: string; shapeMap: string },
): Promise<unknown> {
  const body =
    g.language === 'shacl'
      ? { language: 'shacl', mode: 'warn', shapes: { inline: g.shapes } }
      : {
          language: 'shex',
          mode: 'warn',
          schema: { inline: g.schema, format: 'shexc' },
          shapeMap: g.shapeMap,
        };
  return json(`/api/v1/datasets/${enc(ds)}/settings/validation`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
}
