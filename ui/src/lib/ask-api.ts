// The HTTP calls of C18: checking a query, diagnosing an empty result, recalling memory,
// the memory settings, the suggested examples of stored queries, and from Phase 2 asking
// the server a question, the assistant settings and the history of asked questions.

import { RESULT_BYTES } from './query-stream';
import { json, normalizeResult, request, workspaceRead, type SparklesResult } from './api';

const enc = encodeURIComponent;

const post = (body: unknown, signal?: AbortSignal): RequestInit => ({
  method: 'POST',
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
  signal,
});

/** A suggested term of a check issue. */
export type CheckSuggestion = { term: string; label?: string; count: number; why: string };

export type CheckIssue = {
  code: string;
  severity: 'error' | 'warning';
  message: string;
  term?: string;
  line?: number;
  column?: number;
  suggestions?: CheckSuggestion[];
};

/** A constant IRI of a checked query (`terms: true`), in compact form. */
export type CheckTerm = {
  term: string;
  iri: string;
  kind: 'class' | 'property' | 'entity';
  label?: string;
  /** Triples of a property, instances of a class. */
  count?: number;
  /** An entity's classes, compact. */
  types?: string[];
  occurs: boolean;
};

/** `POST /{ds}/check`: the C17 `check_query` result. */
export type CheckResult = {
  dataset: string;
  commit?: number;
  ok: boolean;
  issues: CheckIssue[];
  estimatedRows?: number;
  terms?: CheckTerm[];
  prefixes: Record<string, string>;
};

export type CheckOptions = {
  explain?: boolean;
  terms?: boolean;
  maxSuggestions?: number;
  reasoning?: import('./api').Reasoning;
  reasoningProfile?: import('./api').QueryTimeProfile;
  at?: string;
  atCommit?: number;
  timeoutSeconds?: number;
  signal?: AbortSignal;
};

/** Check a query against the caller's view without running it. `ds` may name a branch. */
export function checkQuery(ds: string, query: string, opts: CheckOptions = {}) {
  const { signal, ...rest } = opts;
  return json<CheckResult>(`/api/v1/datasets/${enc(ds)}/sparql/check`, {
    ...post({ query, ...rest }),
    ...workspaceRead(signal),
  });
}

/** `POST /{ds}/sparql/diagnose`: why a query has no solutions (MCP `why_empty`). */
export type Diagnosis = {
  dataset: string;
  commit?: number;
  empty: boolean;
  first?: {
    kind: 'pattern' | 'join' | 'filter';
    text: string;
    line?: number;
    column?: number;
    constants: { term: string; occurs: boolean }[];
    issues: CheckIssue[];
  };
  steps: { kind: string; text: string; solutions: boolean | null }[];
  complete: boolean;
  /** Where the fault most likely lies (Phase 2). */
  verdict?: 'query' | 'data' | 'unknown';
  message: string;
  prefixes: Record<string, string>;
};

export function diagnoseQuery(
  ds: string,
  query: string,
  opts: {
    reasoning?: import('./api').Reasoning;
    reasoningProfile?: import('./api').QueryTimeProfile;
    at?: string;
    atCommit?: number;
    signal?: AbortSignal;
  } = {},
) {
  const { signal, ...rest } = opts;
  return json<Diagnosis>(`/api/v1/datasets/${enc(ds)}/sparql/diagnose`, {
    ...post({ query, ...rest }),
    ...workspaceRead(signal),
  });
}

/** `proposed`: a branch asserts the fact and `main` does not. */
export type FactStatus = 'reviewed' | 'unreviewed' | 'proposed';

/** Which searches ran for a query. A server that does not say leaves it out. */
export type SearchedLists = { text: boolean; vector: boolean };

/** The place of a hit in each search, from 1, absent when that search did not find it. */
export type ListRanks = { textRank?: number; vectorRank?: number };

export type RecallFact = {
  s: string;
  p: string;
  o: string;
  citation: number | string;
  status?: FactStatus;
};

export type RecallEntity = ListRanks & {
  iri: string;
  label?: string;
  types: string[];
  seed?: number;
  hop: number;
  facts: RecallFact[];
};

export type RecallCitation = {
  id: number | string;
  graph: string;
  reifier?: string;
  source?: string;
  at?: string;
  by?: string;
  confidence?: number | string;
  recordedBy?: string;
  scope?: string;
  validFrom?: string;
  validTo?: string;
  observedAt?: string;
  reviewedAt?: string;
  claims?: string[];
  quote?: string;
  status?: FactStatus;
};

export type RecallSuperseded = {
  s: string;
  p: string;
  o: string;
  graph: string;
  reifier: string;
  at?: string;
  invalidatedAt?: string;
  replacedBy?: string | string[];
  source?: string;
  by?: string;
  recordedBy?: string;
  scope?: string;
};

export type RecallConflict = {
  s: string;
  p: string;
  values: { o: string; citation: number | string }[];
};

/** `POST /{ds}/recall`: C17's recall result in JSON. */
export type RecallResult = {
  dataset: string;
  commit?: number;
  /** The searches that ran, when the request had a query. */
  search?: SearchedLists;
  entities: RecallEntity[];
  citations: RecallCitation[];
  superseded?: RecallSuperseded[];
  conflicts: RecallConflict[];
  claims?: {
    policy: { name: string; version: number };
    occurrences: {
      id: string;
      claim: string;
      state: string;
      source?: string;
      by?: string;
      decision?: string;
      decisionVersion?: number;
    }[];
    truncated: boolean;
  };
  truncated: boolean;
  prefixes: Record<string, string>;
};

export type RecallRequest = {
  reviewPolicy?: string;
  query?: string;
  seeds?: string[];
  types?: string[];
  graphs?: string[];
  hops?: number;
  seedLimit?: number;
  maxTriples?: number;
  maxBytes?: number;
  includeSuperseded?: boolean;
  statuses?: FactStatus[];
  unreviewedWeight?: number;
  reasoning?: boolean;
  at?: string;
  atCommit?: number;
  timeoutSeconds?: number;
};

/** Recall on a dataset target, `name` or `name@branch`. */
export const recall = (ds: string, req: RecallRequest, signal?: AbortSignal) =>
  json<RecallResult>(`/api/v1/datasets/${enc(ds)}/memory/recall`, post(req, signal));

/** `GET /api/v1/datasets/{ds}/settings/memory`: which graphs hold unreviewed agent memory. */
export type MemorySettings = {
  agentGraphs: string[];
  consolidatedGraph?: string;
  agents: Record<string, { conversationFacts: 'immediate' | 'review' }>;
};

export const memorySettings = (ds: string, signal?: AbortSignal) =>
  json<MemorySettings>(`/api/v1/datasets/${enc(ds)}/settings/memory`, {
    signal,
    cache: 'no-store',
  });

/** A question and query a person suggested as a stored-query example. */
export type Suggestion = {
  id: string;
  question: string;
  query: string;
  explanation?: string;
  by: string;
  at: string;
};

export const suggestExample = (
  ds: string,
  s: { question: string; query: string; explanation?: string },
) => json<Suggestion>(`/api/v1/datasets/${enc(ds)}/query-suggestions`, post(s));

export async function suggestions(ds: string, signal?: AbortSignal): Promise<Suggestion[]> {
  const body = await json<{ suggestions: Suggestion[] }>(
    `/api/v1/datasets/${enc(ds)}/query-suggestions`,
    {
      ...workspaceRead(signal),
      cache: 'no-store',
    },
  );
  return body?.suggestions ?? [];
}

export async function deleteSuggestion(ds: string, id: string): Promise<void> {
  await request(`/api/v1/datasets/${enc(ds)}/query-suggestions?id=${enc(id)}`, {
    method: 'DELETE',
  });
}

// --- asking the server (Phase 2) ------------------------------------------------------

/** A provider and model. */
export type Pair = { provider: string; model: string };

/** What `GET /$/assistant/{ds}` says about asking and server ingestion. */
export type AssistantStatus = {
  models: boolean;
  /** Opaque revision of the installed model configuration. */
  modelRevision?: string;
  historyDays: number;
  ask: boolean;
  reason?: string;
  draft?: Pair[];
  /** Whether an answer can carry a summary. */
  summary?: boolean;
  /** Whether server-side document ingestion can extract facts with an extract provider. */
  ingest?: boolean;
  /** The effective extract role list for this dataset. */
  extract?: Pair[];
};

/** A dataset's `assistant.json` with the server's `status`. */
export type AssistantSettings = {
  enabled?: boolean;
  ask?: boolean;
  ingest?: boolean;
  send?: 'schema' | 'rows' | 'documents';
  sendByProvider?: Record<string, 'schema' | 'rows' | 'documents'>;
  historyDays?: number;
  status?: AssistantStatus;
  [k: string]: unknown;
};

export const assistantSettings = (ds: string, signal?: AbortSignal) =>
  json<AssistantSettings>(`/api/v1/datasets/${enc(ds)}/settings/assistant`, {
    ...workspaceRead(signal),
    cache: 'no-store',
  });

/** The body of `POST /{ds}/ask`. */
export type AskRequest = {
  question: string;
  context?: { question: string; query: string }[];
  clarification?: { id: string; value: string };
  at?: string;
  branch?: string;
  reasoning?: import('./api').Reasoning;
  reasoningProfile?: import('./api').QueryTimeProfile;
  run?: boolean;
  summary?: boolean;
  maxRows?: number;
  tryHarder?: string;
  reviewedOnly?: boolean;
  query?: string;
  /** Answer from the data, from the community reports, or as the question needs (C22 §2.4). */
  mode?: AskMode;
  /** The thread a follow-up continues; the first ask of a thread names none. */
  thread?: string;
  /** The resource on the page the question is asked from. */
  about?: AskAbout;
  /** Review policy for local claim citations or policy-filtered global reports (C25). */
  reviewPolicy?: string;
  /** Matching policy for local entity resolution or global report identity resolution (C25). */
  matchingPolicy?: string;
};

/** The resource a question is about, which the server renders into the question. */
export type AskAbout = { iri: string; kind?: string; label?: string };

export type AskMode = 'auto' | 'local' | 'global';

/** A mapped identity referenced by a community report under a matching policy. */
export type AskResolvedIdentity = {
  entity: string;
  representative: string;
  members: string[];
  membersComplete: boolean;
};

/** A finding of a community report, with the facts it cites as N-Triples terms. */
export type AskFinding = {
  iri: string;
  text: string;
  cites: string[];
  about?: string[];
  claims?: string[];
  decisions?: string[];
};

/** A report a global answer used (C22 §7.2). */
export type AskReport = ListRanks & {
  iri: string;
  title: string;
  level: number;
  status: string;
  rating?: number | null;
  /** The commit the report was written from. */
  sourceCommit?: number;
  reviewPolicy?: { iri: string; version?: number | null; configuration?: string | null };
  identities?: AskResolvedIdentity[];
  findings: AskFinding[];
};

/** A point the reduce step read; the summary's `[n]` markers number them. */
export type AskPoint = {
  n: number;
  text: string;
  score: number;
  reports: string[];
  findings: string[];
};

/** What a global answer read: its points, its reports and how they were chosen. */
export type AskGlobal = {
  points: AskPoint[];
  reports: AskReport[];
  global: {
    level?: number;
    ranking?: 'search' | 'rating';
    /** The searches that ran for the question. */
    search?: SearchedLists;
    reportsGraph?: string;
    selected?: number;
    batches?: number;
    reviewPolicy?: { name: string; iri: string; version: number };
  };
  resolution?: {
    policy: string;
    version: number;
    revision: string | null;
    number: number;
    entities: AskResolvedIdentity[];
  };
};

/** The draft's graph variables for the graph view, with or without `?`. */
export type AskGraph = { subject: string; predicate?: string; object: string };

export type AskDraft = {
  attempt: number;
  role: string;
  provider: string;
  model: string;
  query: string;
  explanation?: string;
  assumptions?: string[];
  graph?: AskGraph | null;
};

export type AskClarify = {
  id: string;
  question: string;
  choices: { label: string; value: string }[];
};

/** The checked query, and from a run its rows in the form `/{ds}/sparql` gives the UI. */
export type AskResult = {
  query?: string;
  explanation?: string;
  assumptions?: string[];
  terms?: CheckTerm[];
  issues?: CheckIssue[];
  graph?: AskGraph | null;
  commit?: number;
  attempt?: number;
  verdict?: 'query' | 'data' | 'unknown';
  limitAdded?: boolean;
  results?: SparklesResult;
};

export type AskSummary = {
  text: string;
  citations: number[];
  rowsSent?: number;
  provider?: string;
  model?: string;
  uncited?: boolean;
  /** In a global answer, the sentences without a marker. */
  uncitedSentences?: string[];
};

export type AskStep = {
  role: string;
  provider: string;
  model: string;
  outcome: string;
  latencyMs?: number;
  inputTokens?: number;
  outputTokens?: number;
  signal?: string;
};

export type AskEscalation = { role: string; from: Pair; to: Pair; signal: string };

export type AskUsage = {
  outcome?: string;
  askId?: string;
  /** The ask's thread: the one the request named, or the ask's own id. */
  threadId?: string;
  inputTokens?: number;
  outputTokens?: number;
  estimatedCost?: number;
  steps?: AskStep[];
  escalations?: AskEscalation[];
  answeredBy?: Pair & { role: string };
  tryHarder?: boolean;
  smallModel?: boolean;
  level?: string;
  notes?: string[];
};

export type AskError = { code: string; message: string; result?: AskResult; resetAt?: string };

/** One server-sent event of an ask. */
export type AskEvent =
  | { event: 'ground'; data: Record<string, unknown> }
  | { event: 'clarify'; data: AskClarify }
  | { event: 'draft'; data: AskDraft }
  | { event: 'escalate'; data: AskEscalation }
  | { event: 'check'; data: CheckResult }
  | { event: 'run'; data: { attempt: number; rows?: number; error?: AskError } }
  | {
      event: 'diagnosis';
      data: { attempt?: number; kind?: string; text?: string } & Partial<Diagnosis>;
    }
  | { event: 'result'; data: AskResult }
  | { event: 'summary'; data: AskSummary }
  | { event: 'scope'; data: { scope: 'global'; provider?: string; model?: string } }
  | {
      event: 'reports';
      data: {
        level?: number;
        ranking?: string;
        search?: SearchedLists;
        reports: Omit<AskReport, 'findings' | 'identities'>[];
        reviewPolicy?: { name: string; iri: string; version: number };
        resolution?: { policy: string; version: number; revision: string | null; number: number };
      };
    }
  | { event: 'global'; data: AskGlobal }
  | { event: 'usage'; data: AskUsage }
  | { event: 'error'; data: AskError };

/**
 * Splits a server-sent event stream into events as its text arrives. Comments and
 * keep-alives are skipped, and an event's `data` lines are joined with newlines.
 */
export class SseParser {
  private buf = '';
  /** The last text ended in a carriage return, whose line feed may come with the next. */
  private cr = false;
  push(text: string): { event: string; data: string }[] {
    if (this.cr && text.startsWith('\n')) text = text.slice(1);
    else if (!text) return [];
    this.cr = text.endsWith('\r');
    this.buf += text.replace(/\r\n?/g, '\n');
    const out: { event: string; data: string }[] = [];
    let end: number;
    while ((end = this.buf.indexOf('\n\n')) >= 0) {
      const block = this.buf.slice(0, end);
      this.buf = this.buf.slice(end + 2);
      let event = 'message';
      const data: string[] = [];
      for (const line of block.split('\n')) {
        if (!line || line.startsWith(':')) continue;
        const i = line.indexOf(':');
        const field = i < 0 ? line : line.slice(0, i);
        const value = i < 0 ? '' : line.slice(i + 1).replace(/^ /, '');
        if (field === 'event') event = value;
        else if (field === 'data') data.push(value);
      }
      if (data.length) out.push({ event, data: data.join('\n') });
    }
    return out;
  }
}

/**
 * Calls `on` for each server-sent event of a response as it arrives, until the response
 * ends or `on` returns false. The connection is given up then, and when `on` throws.
 */
export async function readEvents(
  res: Response,
  on: (event: string, data: string) => boolean | void,
): Promise<void> {
  const parser = new SseParser();
  const deliver = (text: string) =>
    parser.push(text).every(({ event, data }) => on(event, data) !== false);
  const reader = res.body?.getReader();
  if (!reader) {
    deliver((await res.text()) + '\n\n');
    return;
  }
  const dec = new TextDecoder();
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (!deliver(dec.decode(value, { stream: true }))) return;
    }
    deliver(dec.decode() + '\n\n');
  } finally {
    void reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

/**
 * `POST /{ds}/ask` over server-sent events. It calls `on` for each event as it arrives
 * and resolves when the stream ends. A refusal before the stream starts, such as
 * `no-assistant` or `budget-exceeded`, rejects with the `ApiError`.
 */
export async function askStream(
  ds: string,
  body: AskRequest,
  on: (e: AskEvent) => void,
  signal?: AbortSignal,
): Promise<void> {
  const res = await request(`/api/v1/datasets/${enc(ds)}/ai/asks`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream' },
    body: JSON.stringify(body),
    signal,
  });
  // A server error can end the stream or be followed by usage accounting.
  let failed = false;
  let complete = false;
  const checkEnd = () => {
    if (signal?.aborted) throw new DOMException('Stopped', 'AbortError');
    if (!complete && !failed)
      throw new Error('Incomplete answer. The stream ended before the final usage event.');
  };
  const parser = new SseParser();
  const deliver = (text: string) => {
    for (const { event, data } of parser.push(text)) {
      if (complete || (failed && event !== 'usage')) continue;
      let parsed: unknown;
      try {
        parsed = JSON.parse(data);
      } catch {
        throw new Error('Incomplete answer. The stream contained an invalid event.');
      }
      if (event === 'error') failed = true;
      if (event === 'usage' && parsed && typeof parsed === 'object') complete = true;
      if (event === 'result') {
        const r = parsed as AskResult;
        if (r.results) {
          const { rows, triples, quads } = r.results;
          if (
            body.maxRows != null &&
            (rows?.length ?? 0) + (triples?.length ?? 0) + (quads?.length ?? 0) > body.maxRows
          )
            throw new Error(
              'The answer exceeds the requested row limit. Narrow the question and try again.',
            );
          r.results = normalizeResult(r.results);
        }
      }
      on({ event, data: parsed } as AskEvent);
    }
  };
  const reader = res.body?.getReader();
  if (!reader) {
    deliver((await res.text()) + '\n\n');
    checkEnd();
    return;
  }
  const dec = new TextDecoder();
  let bytes = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      bytes += value.byteLength;
      if (bytes > RESULT_BYTES)
        throw new Error(
          'The answer exceeds the preview byte limit. Narrow the question and try again.',
        );
      deliver(dec.decode(value, { stream: true }));
    }
    deliver(dec.decode() + '\n\n');
    checkEnd();
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

/** One entry of the caller's server-side history. */
export type AskRecord = {
  id: string;
  at: string;
  question: string;
  query?: string;
  commit?: number;
  result: string;
  outcome: 'none' | 'accepted' | 'edited' | 'rejected';
  note?: string;
  mode?: 'local' | 'global';
  /** The reports a global answer used, while the caller may read them. */
  reports?: string[];
  /** The ask's thread; a record kept before threads is its own. */
  thread?: string;
  about?: AskAbout;
  /** The stored answer, kept with records from format 2 of the history. */
  answer?: AskStoredAnswer;
  /** The answer was kept, but the caller's view no longer covers what it read. */
  answerWithheld?: boolean;
  /** The branch the ask read, when it was not main. */
  branch?: string;
  /** The pipeline's routing record, with its steps. */
  routing?: unknown;
};

/** What a history record keeps of an answer: never its rows. */
export type AskStoredAnswer = {
  explanation?: string;
  assumptions?: string[];
  summary?: {
    text: string;
    citations?: number[];
    rowsSent?: number;
    provider?: string;
    model?: string;
    uncited?: boolean;
  };
  global?: {
    points?: { n: number; text: string; reports?: string[] }[];
    reports?: { iri: string; title?: string }[];
    uncitedSentences?: string[];
    reviewPolicy?: { name: string; iri: string; version: number };
  };
  graph?: AskGraph;
  verdict?: 'query' | 'data' | 'unknown';
  diagnosis?: string;
  notes?: string[];
  clarify?: { question: string; choices: { label: string; value: string }[] };
  error?: { code?: string; message?: string };
  entities?: string[];
  communities?: string[];
};

export async function askHistory(
  ds: string,
  signal?: AbortSignal,
  o: { limit?: number; thread?: string } = {},
): Promise<AskRecord[]> {
  const q = new URLSearchParams({ limit: String(o.limit ?? 50) });
  if (o.thread) q.set('thread', o.thread);
  const body = await json<{ asks: AskRecord[] }>(`/api/v1/datasets/${enc(ds)}/ai/asks?${q}`, {
    ...workspaceRead(signal),
    cache: 'no-store',
  });
  return body?.asks ?? [];
}

export async function deleteAsk(ds: string, id?: string): Promise<void> {
  await request(`/api/v1/datasets/${enc(ds)}/ai/asks${id ? `?id=${enc(id)}` : ''}`, {
    method: 'DELETE',
  });
}

export type Feedback = 'accepted' | 'edited' | 'rejected';

export async function askFeedback(ds: string, id: string, outcome: Feedback): Promise<void> {
  await request(`/api/v1/datasets/${enc(ds)}/ai/asks/${enc(id)}/feedback`, post({ outcome }));
}
