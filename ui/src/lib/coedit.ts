// Real-time co-editing client and live-merge helpers for the Ontology Workbench
// (docs/specs/U12-ontology-workbench/SPEC.md, roadmap item 629).
import { ApiError, request } from './api';
import { SseParser } from './ask-api';
import type { AxiomItem, Op } from './ontology';

export type PresenceMode = 'viewing' | 'editing';

export interface CoeditEditor {
  sessionId: string;
  user: string;
  displayName: string;
  mode: PresenceMode;
  joinedAt: number;
  lastSeen: number;
}

export interface CoeditPresenceResponse {
  dataset: string;
  branch: string;
  graph: string | null;
  entity: string;
  sessionId?: string;
  ttlSeconds: number;
  editors: CoeditEditor[];
}

export interface CoeditAxiomSummary {
  axiom: unknown;
  ofn: string;
}

export interface CoeditPresenceEvent {
  type: 'presence';
  action: 'snapshot' | 'join' | 'heartbeat' | 'leave' | 'expired';
  sessionId?: string;
  headCommit?: number;
  ttlSeconds?: number;
  editors: CoeditEditor[];
}

export interface CoeditDeltaEvent {
  type: 'delta';
  commit: number;
  parentCommit: number;
  author?: string;
  message?: string;
  graph: string | null;
  entity: string;
  added: CoeditAxiomSummary[];
  removed: CoeditAxiomSummary[];
  truncated: boolean;
}

export interface CoeditResyncEvent {
  type: 'resync';
  headCommit: number;
  ttlSeconds: number;
  editors: CoeditEditor[];
}

export interface CoeditErrorEvent {
  type: 'error';
  code?: string;
  error: string;
}

export type CoeditEvent =
  | CoeditPresenceEvent
  | CoeditDeltaEvent
  | CoeditResyncEvent
  | CoeditErrorEvent;

export interface CoeditConflictItem {
  kind: 'axiom-removed-remotely' | 'axiom-modified-remotely' | 'entity-removed-remotely' | string;
  axiom?: unknown;
  ofn?: string;
  message: string;
}

export interface CoeditConflictBody {
  error: string;
  code: 'coedit-conflict';
  baseCommit: number;
  headCommit: number;
  conflicts: CoeditConflictItem[];
  remoteAdded: CoeditAxiomSummary[];
  remoteRemoved: CoeditAxiomSummary[];
  remoteTruncated: boolean;
}

export interface RemoteMergeResult {
  status: 'unchanged' | 'merged' | 'conflict';
  remoteAdded: AxiomItem[];
  remoteRemoved: AxiomItem[];
  conflictingOfns: string[];
}

export interface CoeditMergeTarget {
  entity: string;
  base: number;
}

export type CoeditStreamAction =
  | { kind: 'presence'; editors: CoeditEditor[]; reload: boolean }
  | { kind: 'reload'; editors?: CoeditEditor[] }
  | { kind: 'stop'; status: string }
  | { kind: 'ignore' };

const enc = encodeURIComponent;

/** Create a random per-tab presence session identifier. */
export function createCoeditSessionId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return `wb-${crypto.randomUUID()}`;
  }
  return `wb-${Math.random().toString(36).slice(2)}-${Date.now().toString(36)}`;
}

/** Join or refresh presence for an entity in the Ontology Workbench. */
export async function joinPresence(
  target: string,
  req: {
    entity: string;
    graph?: string | null;
    sessionId: string;
    displayName?: string;
    mode?: PresenceMode;
  },
  signal?: AbortSignal,
): Promise<CoeditPresenceResponse> {
  const res = await request(`/$/ontology/${enc(target)}/coedit/presence`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      entity: req.entity,
      ...(req.graph ? { graph: req.graph } : {}),
      sessionId: req.sessionId,
      ...(req.displayName ? { displayName: req.displayName } : {}),
      mode: req.mode ?? 'viewing',
    }),
    signal,
  });
  return (await res.json()) as CoeditPresenceResponse;
}

/** Remove an active presence session for an entity. */
export async function leavePresence(
  target: string,
  entity: string,
  sessionId: string,
  graph?: string | null,
): Promise<void> {
  const params = new URLSearchParams({ entity, sessionId });
  if (graph) params.set('graph', graph);
  await request(`/$/ontology/${enc(target)}/coedit/presence?${params.toString()}`, {
    method: 'DELETE',
  });
}

/**
 * Subscribe to the SSE co-editing stream for one entity. Resolves when the stream closes
 * cleanly or is aborted via `signal`.
 */
export async function streamCoedit(
  target: string,
  opts: {
    entity: string;
    graph?: string | null;
    sessionId?: string;
  },
  onEvent: (ev: CoeditEvent) => void,
  signal: AbortSignal,
): Promise<void> {
  const params = new URLSearchParams({ entity: opts.entity });
  if (opts.graph) params.set('graph', opts.graph);
  if (opts.sessionId) params.set('sessionId', opts.sessionId);
  const res = await request(`/$/ontology/${enc(target)}/coedit/stream?${params.toString()}`, {
    headers: { Accept: 'text/event-stream' },
    signal,
  });
  const parser = new SseParser();
  const deliver = (text: string) => {
    for (const { event, data } of parser.push(text)) {
      if (!data) continue;
      try {
        const parsed = JSON.parse(data) as Record<string, unknown>;
        if (event === 'presence') {
          onEvent({
            type: 'presence',
            action: (parsed.action as CoeditPresenceEvent['action']) ?? 'snapshot',
            sessionId: typeof parsed.sessionId === 'string' ? parsed.sessionId : undefined,
            headCommit: typeof parsed.headCommit === 'number' ? parsed.headCommit : undefined,
            ttlSeconds: typeof parsed.ttlSeconds === 'number' ? parsed.ttlSeconds : undefined,
            editors: Array.isArray(parsed.editors) ? (parsed.editors as CoeditEditor[]) : [],
          });
        } else if (event === 'delta') {
          onEvent({
            type: 'delta',
            commit: Number(parsed.commit ?? 0),
            parentCommit: Number(parsed.parentCommit ?? 0),
            author: typeof parsed.author === 'string' ? parsed.author : undefined,
            message: typeof parsed.message === 'string' ? parsed.message : undefined,
            graph: typeof parsed.graph === 'string' ? parsed.graph : null,
            entity: String(parsed.entity ?? opts.entity),
            added: Array.isArray(parsed.added) ? (parsed.added as CoeditAxiomSummary[]) : [],
            removed: Array.isArray(parsed.removed) ? (parsed.removed as CoeditAxiomSummary[]) : [],
            truncated: Boolean(parsed.truncated),
          });
        } else if (event === 'resync') {
          onEvent({
            type: 'resync',
            headCommit: Number(parsed.headCommit ?? 0),
            ttlSeconds: Number(parsed.ttlSeconds ?? 45),
            editors: Array.isArray(parsed.editors) ? (parsed.editors as CoeditEditor[]) : [],
          });
        } else if (event === 'error') {
          onEvent({
            type: 'error',
            code: typeof parsed.code === 'string' ? parsed.code : undefined,
            error: typeof parsed.error === 'string' ? parsed.error : 'Co-editing stream error',
          });
        }
      } catch {
        /* ignore malformed JSON frame */
      }
    }
  };
  const reader = res.body?.getReader();
  if (!reader) return;
  const dec = new TextDecoder();
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    deliver(dec.decode(value, { stream: true }));
  }
}

/** Extract a structured `409 coedit-conflict` payload from an `ApiError`, or null. */
export function parseCoeditConflict(e: unknown): CoeditConflictBody | null {
  if (!(e instanceof ApiError) || e.status !== 409 || e.code !== 'coedit-conflict') return null;
  const body = e.body as Record<string, unknown> | null | undefined;
  if (!body || typeof body !== 'object') return null;
  return {
    error: typeof body.error === 'string' ? body.error : e.message,
    code: 'coedit-conflict',
    baseCommit: typeof body.baseCommit === 'number' ? body.baseCommit : 0,
    headCommit: typeof body.headCommit === 'number' ? body.headCommit : 0,
    conflicts: Array.isArray(body.conflicts) ? (body.conflicts as CoeditConflictItem[]) : [],
    remoteAdded: Array.isArray(body.remoteAdded) ? (body.remoteAdded as CoeditAxiomSummary[]) : [],
    remoteRemoved: Array.isArray(body.remoteRemoved)
      ? (body.remoteRemoved as CoeditAxiomSummary[])
      : [],
    remoteTruncated: Boolean(body.remoteTruncated),
  };
}

/**
 * Stable per-row keys for an ontology frame section: each row is keyed by its section,
 * its axiom OFN and its duplicate occurrence count (not its positional index), so
 * inserting or removing an earlier row never remounts an open annotation draft.
 */
export function stableRowKeys(
  sectionId: string,
  rows: readonly { item: { ofn: string } }[],
): string[] {
  const seen = new Map<string, number>();
  return rows.map((r) => {
    const ofn = r.item.ofn;
    const occ = seen.get(ofn) ?? 0;
    seen.set(ofn, occ + 1);
    return `${sectionId}:${ofn}#${occ}`;
  });
}

/**
 * Combine incoming refreshed entity axioms with any base axioms that hold an active local
 * draft (`activeDraftOfns`) and were removed or replaced remotely, so clicking "Keep my
 * draft" keeps those rows mounted until the draft is saved or discarded.
 */
export function retainDraftRows(
  baseItems: readonly AxiomItem[],
  incomingItems: readonly AxiomItem[],
  activeDraftOfns: ReadonlySet<string>,
): AxiomItem[] {
  if (activeDraftOfns.size === 0) return [...incomingItems];
  const incomingOfns = new Set(incomingItems.map((it) => it.ofn));
  const kept: AxiomItem[] = [];
  for (const it of baseItems) {
    if (activeDraftOfns.has(it.ofn) && !incomingOfns.has(it.ofn)) {
      kept.push(it);
      incomingOfns.add(it.ofn);
    }
  }
  return kept.length ? [...incomingItems, ...kept] : [...incomingItems];
}

/**
 * Decide whether an `OntoPreview` operation opts into concurrent axiom-level merge.
 * Only an explicit Workbench frame `coedit` target on an `'axioms'` op enables merge;
 * Browse, Thesaurus, Shapes and Workbench bulk/tree/header ops keep strict `If-Match`.
 */
export function writeCoeditOpts(
  coedit: CoeditMergeTarget | null | undefined,
  opKind: Op['kind'],
): { merge?: boolean; head?: number; entity?: string } {
  if (!coedit || opKind !== 'axioms') return {};
  return {
    merge: true,
    head: coedit.base,
    entity: coedit.entity,
  };
}

/**
 * Decide the UI action for one co-editing SSE event, including snapshot catch-up across
 * disconnects or rotations, resync reloads, truncated/content-free deltas and
 * `access-changed` revocation stops.
 */
export function nextCoeditAction(
  ev: CoeditEvent,
  ctx: { frameCommit: number | null; ownCommits: ReadonlySet<number> },
): CoeditStreamAction {
  if (ev.type === 'presence') {
    const reload =
      ev.action === 'snapshot' && ev.headCommit != null && ev.headCommit > (ctx.frameCommit ?? -1);
    return { kind: 'presence', editors: ev.editors, reload };
  }
  if (ev.type === 'resync') {
    return { kind: 'reload', editors: ev.editors };
  }
  if (ev.type === 'delta') {
    if (ctx.ownCommits.has(ev.commit)) return { kind: 'ignore' };
    const contentFree = ev.added.length === 0 && ev.removed.length === 0;
    if (ev.truncated || contentFree || ev.commit > (ctx.frameCommit ?? -1)) {
      return { kind: 'reload' };
    }
    return { kind: 'ignore' };
  }
  if (ev.code === 'access-changed') {
    return {
      kind: 'stop',
      status: ev.error || 'Access changed; reload to reconnect live co-editing.',
    };
  }
  return { kind: 'reload' };
}

/**
 * Decide whether a co-editing stream transport/HTTP error should stop retries (`403`/`404`)
 * or retry with backoff.
 */
export function coeditStreamErrorAction(err: unknown): { stop: boolean; status: string | null } {
  if (err instanceof ApiError && err.status === 403) {
    return { stop: true, status: 'Live co-editing stopped: read access denied.' };
  }
  if (err instanceof ApiError && err.status === 404) {
    return { stop: true, status: 'Live co-editing unavailable for this ontology.' };
  }
  return { stop: false, status: null };
}

/**
 * Classify an incoming remote entity update against the local editor's accepted axioms
 * and currently active draft targets (`activeDraftOfns`, the OFN strings of existing
 * axioms currently open for editing).
 *
 * Non-conflicting remote changes (even when the user has unsaved add-form drafts or is
 * editing a different axiom) return `'merged'` so the UI can apply them live without
 * clobbering unsaved local edits. If a remote change removes or alters an axiom the user
 * is actively editing, returns `'conflict'` with the conflicting OFN strings.
 */
export function classifyRemoteEntityUpdate(
  baseItems: AxiomItem[],
  incomingItems: AxiomItem[],
  activeDraftOfns: ReadonlySet<string>,
): RemoteMergeResult {
  const baseByOfn = new Map<string, AxiomItem>();
  for (const it of baseItems) baseByOfn.set(it.ofn, it);
  const nextByOfn = new Map<string, AxiomItem>();
  for (const it of incomingItems) nextByOfn.set(it.ofn, it);

  const remoteAdded: AxiomItem[] = [];
  const remoteRemoved: AxiomItem[] = [];
  for (const [ofn, it] of nextByOfn) {
    if (!baseByOfn.has(ofn)) remoteAdded.push(it);
  }
  for (const [ofn, it] of baseByOfn) {
    if (!nextByOfn.has(ofn)) remoteRemoved.push(it);
  }

  if (remoteAdded.length === 0 && remoteRemoved.length === 0) {
    return { status: 'unchanged', remoteAdded, remoteRemoved, conflictingOfns: [] };
  }

  const removedOfns = new Set(remoteRemoved.map((it) => it.ofn));
  const conflictingOfns: string[] = [];
  for (const draftOfn of activeDraftOfns) {
    if (removedOfns.has(draftOfn)) conflictingOfns.push(draftOfn);
  }
  conflictingOfns.sort();

  return {
    status: conflictingOfns.length > 0 ? 'conflict' : 'merged',
    remoteAdded,
    remoteRemoved,
    conflictingOfns,
  };
}

/** Filter a presence list to editors other than the current tab's `selfSessionId`. */
export function otherEditors(editors: CoeditEditor[], selfSessionId: string): CoeditEditor[] {
  return editors.filter((e) => e.sessionId !== selfSessionId);
}

/** Two-letter uppercase initials for a presence avatar badge. */
export function editorInitials(name: string): string {
  const parts = name
    .trim()
    .split(/[\s._-]+/)
    .filter(Boolean);
  if (parts.length === 0) return '?';
  if (parts.length === 1) return parts[0].slice(0, 2).toUpperCase();
  return (parts[0][0] + parts[parts.length - 1][0]).toUpperCase();
}
