import type { PollRetry } from '../poll';
import { RESULT_BYTES } from '../query-stream';
import { boundedText, enc, json, jsonBody, request, workspaceRead } from './client';
import type { Commit } from './commits';
import type { Term } from './query-results';

/** The state a read with `at` saw, from its response headers. */
export type AtInfo = {
  /** canonical selector: `head`, `commit:42`, `time:…`, `snapshot:NAME` */
  selector: string;
  commit: number | null;
  head: number | null;
  /** a past state (the server sent `Memento-Datetime`) */
  historical: boolean;
  /** `Memento-Datetime` as an ISO time, for a past state */
  datetime: string | null;
};

/** The `Sparkles-At` family of headers, or undefined when the read had no `at`. */
export function atInfo(h: Headers): AtInfo | undefined {
  const selector = h.get('Sparkles-At');
  if (!selector) return undefined;
  const num = (v: string | null) => (v != null && /^\d+$/.test(v) ? Number(v) : null);
  const memento = h.get('Memento-Datetime');
  const t = memento ? new Date(memento) : null;
  return {
    selector,
    commit: num(h.get('Sparkles-Commit')),
    head: num(h.get('Sparkles-Head')),
    historical: memento != null,
    datetime: t && !Number.isNaN(t.getTime()) ? t.toISOString() : null,
  };
}

/** A named snapshot: a durable name for a commit that keeps it readable. */
export type NamedSnapshot = {
  name: string;
  /** `snapshot:NAME` */
  ref: string;
  seq: number;
  /** the pinned commit's metadata (null once the catalog no longer has it) */
  commit: Commit | null;
  created: string;
  /** when the pin lapses, or null */
  expires: string | null;
  note: string | null;
  generation: string | null;
  reconstructable: boolean;
};

export type SnapshotList = {
  dataset: string;
  datasetId: string;
  head: number;
  snapshots: NamedSnapshot[];
};

/** `GET /api/v1/datasets/{ds}/snapshots`, sorted by commit then name. */
export const snapshots = (ds: string, signal?: AbortSignal) =>
  json<SnapshotList>(`/api/v1/datasets/${enc(ds)}/snapshots`, {
    ...workspaceRead(signal),
    cache: 'no-store',
  });

/**
 * `POST /api/v1/datasets/{ds}/snapshots`: pin `at` (default the head) as `name`. `expires` is an RFC 3339
 * time or a duration from now (`90s`, `30m`, `12h`, `7d`, `2w`). Creating a name that
 * already pins the same commit succeeds again; another commit is a 409.
 */
export const createSnapshot = (
  ds: string,
  body: { name: string; at?: string; note?: string; expires?: string },
) => json<NamedSnapshot>(`/api/v1/datasets/${enc(ds)}/snapshots`, jsonBody(body));

/** `DELETE /api/v1/datasets/{ds}/snapshots/{name}`; the history only it kept is collected. */
export const deleteSnapshot = (ds: string, name: string) =>
  json<unknown>(`/api/v1/datasets/${enc(ds)}/snapshots/${enc(name)}`, { method: 'DELETE' });

export type Retention = {
  keepCommits: number | null;
  /** seconds, as `"86400s"` */
  keepAge: string | null;
  maxBytes?: number | null;
};

export type PinSchedule = { prefix: string; every: string; keepLast: number };

/** `GET /api/v1/datasets/{ds}/settings/retention`: retained generations, readable commits and retention. */
export type HistoryStatus = {
  dataset: string;
  datasetId: string;
  head: number;
  oldestReconstructable: number | null;
  reconstructable: { from: number; to: number }[];
  bytes: number;
  generations: {
    name: string;
    baseSeq: number;
    endSeq: number;
    bytes: number;
    current: boolean;
    heldBy: string[];
  }[];
  retention: Retention;
  schedules?: PinSchedule[];
  snapshots: number;
  /** The change log's files, null without one; absent on servers that predate it. */
  changeLog?: { enabled: boolean; segments: number; bytes: number; maxBytes: number } | null;
};

export const history = (ds: string, signal?: AbortSignal, retry?: PollRetry) =>
  json<HistoryStatus>(`/api/v1/datasets/${enc(ds)}/settings/retention`, {
    signal,
    retry,
    cache: 'no-store',
  });

export type DiffQuad = {
  op: '+' | '-';
  subject: string;
  predicate: string;
  object: string;
  /** null for the default graph */
  graph: string | null;
};

/** `GET /{ds}/diff`: the net change from one state to another. */
export type Diff = {
  dataset: string;
  datasetId: string;
  from: { selector: string; commit: Commit };
  to: { selector: string; commit: Commit };
  added: number;
  removed: number;
  /** `log` (read from the write-ahead logs), `compare` (state against state) or `same` */
  method: 'log' | 'compare' | 'same';
  /** with `quads`: removals first, then additions */
  quads?: DiffQuad[];
};

export type DiffOptions = {
  /** default: the commit before `to` */
  from?: string;
  /** default: the head */
  to?: string;
  /** an IRI, or `default` */
  graph?: string;
  /** list the changed quads (at most `limit` of them) */
  quads?: boolean;
  limit?: number;
  /** a diff across branches: `from` is read on `fromBranch` (its head by default), `to` on `toBranch` */
  fromBranch?: string;
  toBranch?: string;
  /** only the changes whose subject or object is one of these terms (IRIs or N-Triples) */
  terms?: string[];
  signal?: AbortSignal;
};

/**
 * One group of `GET /{ds}/diff?group=class`: the changes with one subject class, predicate
 * and class or kind of object. IRIs are given without angle brackets.
 */
export type DiffGroup = {
  /** Read at the `to` state for an addition and at the `from` state for a removal. */
  subjectClass: string | null;
  predicate: string;
  /** The object of `rdf:type` is the class it names. */
  object: { class: string | null } | { literal: string } | { iri: true };
  added: number;
  removed: number;
};

/** `GET /{ds}/diff?group=class`: a diff's counts by class, without the quads. */
export type GroupedDiff = Omit<Diff, 'quads'> & {
  group: 'class';
  /** The groups found, of which `groups` lists at most `limit`. */
  groupCount: number;
  truncated: boolean;
  /** The largest groups first. */
  groups: DiffGroup[];
};

function diffParams(opts: DiffOptions): URLSearchParams {
  const p = new URLSearchParams();
  if (opts.from) p.set('from', opts.from);
  if (opts.to) p.set('to', opts.to);
  if (opts.graph) p.set('graph', opts.graph);
  if (opts.quads) p.set('quads', 'true');
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.fromBranch) p.set('fromBranch', opts.fromBranch);
  if (opts.toBranch) p.set('toBranch', opts.toBranch);
  for (const t of opts.terms ?? []) p.append('term', t);
  return p;
}

/** The diff's counts grouped by class (`group=class`): `quads` does not apply. */
export function diffGroups(
  ds: string,
  opts: Omit<DiffOptions, 'quads'> = {},
): Promise<GroupedDiff> {
  const p = diffParams({ ...opts, quads: false });
  p.set('group', 'class');
  return json<GroupedDiff>(`/api/v1/datasets/${enc(ds)}/diff?${p}`, workspaceRead(opts.signal));
}

export function diff(ds: string, opts: DiffOptions = {}): Promise<Diff> {
  const qs = diffParams(opts).toString();
  return json<Diff>(
    `/api/v1/datasets/${enc(ds)}/diff${qs ? `?${qs}` : ''}`,
    workspaceRead(opts.signal),
  );
}

/** `POST /{ds}/sparql/diff`: the rows a SELECT query returns at one state and not the other. */
export type SparqlDiff = {
  dataset: string;
  datasetId: string;
  from: { selector: string; commit: Commit };
  to: { selector: string; commit: Commit };
  vars: string[];
  /** Rows at the earlier and the later state. */
  fromRows: number;
  toRows: number;
  /** Rows both have, counted as a bag. */
  same: number;
  /** Rows only the later state has, and only the earlier one has. */
  added: number;
  removed: number;
  addedRows: Partial<Record<string, Term>>[];
  removedRows: Partial<Record<string, Term>>[];
  /** A list was cut at `limit` rows. */
  truncated: { added: boolean; removed: boolean };
};

export type SparqlDiffOptions = {
  query: string;
  /** The earlier state, as a selector of `at`. */
  from: string;
  /** The later state (default: the head). */
  to?: string;
  /** The most rows listed for each side (default 100). */
  limit?: number;
  reasoning?: boolean;
  signal?: AbortSignal;
};

/** Compare a SELECT query between two states on the server. */
export async function sparqlDiff(ds: string, opts: SparqlDiffOptions): Promise<SparqlDiff> {
  const p = new URLSearchParams({ from: opts.from });
  if (opts.to) p.set('to', opts.to);
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.reasoning != null) p.set('reasoning', String(opts.reasoning));
  const response = await request(
    `/api/v1/datasets/${enc(ds)}/sparql/diff?${p}`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/sparql-query', Accept: 'application/json' },
      body: opts.query,
      ...workspaceRead(opts.signal),
    },
    RESULT_BYTES,
  );
  return JSON.parse(await boundedText(response, RESULT_BYTES)) as SparqlDiff;
}

/** One recorded change of `GET /{ds}/history`. */
export type HistoryChange = {
  op: 'add' | 'remove';
  subject: string;
  predicate: string;
  object: string;
  /** null for the default graph */
  graph: string | null;
  commit: number;
  timestamp: string;
  kind: string;
  author?: string;
  message?: string;
};

/** `GET /{ds}/history`: the recorded changes of a range of commits. */
export type HistoryChanges = {
  dataset: string;
  datasetId: string;
  head: number;
  from: number;
  to: number;
  truncated: boolean;
  changes: HistoryChange[];
  /** commits whose changes the change log does not hold */
  unrecorded: {
    from: number;
    to: number;
    reason: 'before-log' | 'bulk' | 'gap';
  }[];
};

export type HistoryOptions = {
  /** N-Triples terms or bare IRIs. A list matches any of its terms. */
  subject?: string | readonly string[];
  predicate?: string | readonly string[];
  object?: string | readonly string[];
  /** an IRI, or `default` */
  graph?: string;
  from?: string;
  to?: string;
  op?: 'add' | 'remove';
  order?: 'asc' | 'desc';
  limit?: number;
  signal?: AbortSignal;
};

export function historyChanges(ds: string, opts: HistoryOptions = {}): Promise<HistoryChanges> {
  const p = new URLSearchParams();
  for (const k of [
    'subject',
    'predicate',
    'object',
    'graph',
    'from',
    'to',
    'op',
    'order',
  ] as const) {
    const v = opts[k];
    if (typeof v === 'string') {
      if (v) p.set(k, v);
    } else for (const term of v ?? []) p.append(k, term);
  }
  if (opts.limit != null) p.set('limit', String(opts.limit));
  const qs = p.toString();
  return json<HistoryChanges>(`/api/v1/datasets/${enc(ds)}/changes${qs ? `?${qs}` : ''}`, {
    ...workspaceRead(opts.signal),
    cache: 'no-store',
  });
}
