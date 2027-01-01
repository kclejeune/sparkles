// Real-time co-editing client and live-merge helpers for the Ontology Workbench
// (docs/specs/U12-ontology-workbench/SPEC.md, roadmap item 629).
import { ApiError, request } from './api';
import { PollRetry } from './poll';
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
  entityRemoved: boolean;
  kindChanged: boolean;
}

export interface FrameEditGuardInput {
  readonly: boolean;
  origin: string;
  frameSource: string;
  frameCommit: number | null;
  summaryCommit: number | null;
  frameFor: string | null;
  selected: string | null;
  frameError: string | null;
  frameMissing: boolean;
  /** Pre-deletion commit of a kept draft, when recovering across a remote entity deletion. */
  mergeBase?: number | null;
  /** True only when the frame is submitting a draft explicitly kept across a remote conflict. */
  keptDraft?: boolean;
}

export interface DraftSlotsSnapshot {
  annotationIds: Iterable<string>;
  adding: Record<string, string>;
  assertProp: string;
  assertValue: string;
  assertLang?: string;
  /** True when `assertProp` (and `assertCarriedLang`) is only carried forward from an earlier submitted assertion. */
  assertPropCarried?: boolean;
  /** Language tag carried forward from that earlier submission. */
  assertCarriedLang?: string;
  busy?: string | null;
}

export interface FrameSlotEditInput {
  parentReadonly: boolean;
  hasConflict: boolean;
  sourceSynced: boolean;
  entityMissing: boolean;
  retainedDraft: boolean;
  retainedSlots: ReadonlySet<string> | null;
  slot: string | null;
}

export interface CoeditRoomHandle {
  readonly sessionId: string;
  setCanEdit(canEdit: boolean): void;
  setDrafting(drafting: boolean): void;
  /**
   * Compare the head that an opening snapshot named while the page's first read was in
   * flight with what that read settled on. Call it whenever a read of the head settles,
   * whether it succeeds or fails.
   */
  reconcileHead(): void;
  stop(): Promise<void>;
}

export interface CoeditRoomTransport {
  createSessionId?: () => string;
  join?: typeof joinPresence;
  leave?: typeof leavePresence;
  stream?: typeof streamCoedit;
  sleep?: (ms: number, signal: AbortSignal) => Promise<void>;
  heartbeatIntervalMs?: number;
  reloadDebounceMs?: number;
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
  retry?: PollRetry,
): Promise<CoeditPresenceResponse> {
  const res = await request(`/api/v1/datasets/${enc(target)}/ontology/coedit/presence`, {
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
    retry,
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
  await request(`/api/v1/datasets/${enc(target)}/ontology/coedit/presence?${params.toString()}`, {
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
  retry?: PollRetry,
): Promise<void> {
  const params = new URLSearchParams({ entity: opts.entity });
  if (opts.graph) params.set('graph', opts.graph);
  if (opts.sessionId) params.set('sessionId', opts.sessionId);
  const res = await request(
    `/api/v1/datasets/${enc(target)}/ontology/coedit/stream?${params.toString()}`,
    {
      headers: { Accept: 'text/event-stream' },
      retry,
      signal,
    },
  );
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
 * The commit that the co-editing stream compares its events with: the commit of the frame
 * on screen, or while the frame is being read, the commit of the head it is read at. It is
 * `null` until the head is known. After a failed read it is older than every commit, so
 * that the snapshot of the next connection reads again.
 */
export function coeditBaseCommit(state: {
  frameCommit: number | null;
  headCommit: number | null;
  failed: boolean;
}): number | null {
  return state.frameCommit ?? (state.failed ? -1 : state.headCommit);
}

/**
 * Decide the UI action for one co-editing SSE event, including snapshot catch-up across
 * disconnects or rotations, resync reloads, truncated/content-free deltas and
 * `access-changed` revocation stops. A `null` `frameCommit` is a page that is still reading
 * its first head. A snapshot cannot be compared with it yet, so the room keeps the head it
 * names until that read settles (`CoeditRoomHandle.reconcileHead`). A delta reads again at
 * once, since the read in flight may have missed the commit it names.
 */
export function nextCoeditAction(
  ev: CoeditEvent,
  ctx: { frameCommit: number | null; ownCommits: ReadonlySet<number> },
): CoeditStreamAction {
  if (ev.type === 'presence') {
    const reload =
      ev.action === 'snapshot' &&
      ev.headCommit != null &&
      ctx.frameCommit != null &&
      ev.headCommit > ctx.frameCommit;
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
 * Outer mount key for `<OntoFrame>`: scoped to `(target, graph, selected)` without
 * `frameKind`, so remote deletion of a non-Class entity (whose fallback kind is Class)
 * or a same-entity kind change never destroys the mounted frame and its unsaved draft.
 */
export function frameMountKey(target: string, graph: string | null, selected: string): string {
  return `${target}|${graph}|${selected}`;
}

/**
 * Invoke an annotation `onchange` handler before clearing the open draft form.
 * Returns `false` and skips `onAccept` when the parent rejects the edit so the user's
 * unsaved draft and any retained frame row stay intact.
 */
export function commitAnnotationSave(
  onchange: () => boolean | void,
  onAccept: () => void,
): boolean {
  if (onchange() === false) return false;
  onAccept();
  return true;
}

/**
 * Decide whether the property-assertion form currently holds an unsaved draft.
 * A property selection (and language tag) carried forward after a prior submission
 * (`assertPropCarried: true`) does not count as a draft until the user enters a value,
 * edits the property, or edits the language tag (including intentionally clearing a
 * carried tag).
 */
export function hasAssertionDraft(state: {
  assertProp: string;
  assertValue: string;
  assertLang?: string;
  assertPropCarried?: boolean;
  assertCarriedLang?: string;
}): boolean {
  if (state.assertValue.trim()) return true;
  if (state.assertPropCarried) {
    return (
      Boolean(state.assertProp.trim()) &&
      state.assertLang !== undefined &&
      state.assertLang !== (state.assertCarriedLang ?? '')
    );
  }
  return Boolean(state.assertProp.trim());
}

/**
 * Capture the frame input slots that currently hold an unsaved draft, so keeping a draft
 * across remote entity deletion unlocks only those specific inputs and never exposes fresh
 * edit controls on the missing frame.
 */
export function collectDraftSlots(state: DraftSlotsSnapshot): Set<string> {
  const slots = new Set<string>();
  for (const id of state.annotationIds) {
    slots.add(`ann:${id}`);
  }
  for (const [sec, val] of Object.entries(state.adding)) {
    if (val.trim()) slots.add(`add:${sec}`);
  }
  if (hasAssertionDraft(state)) {
    slots.add('assert');
  }
  if (state.busy) {
    slots.add(`add:${state.busy}`);
  }
  return slots;
}

/**
 * Compute the captured missing-frame recovery slot set across a "Keep my draft" rebase.
 *
 * A `null` previous value means missing-frame recovery has not captured slots yet (even if
 * `retainedDraft` is already true from an earlier conflict while the entity still existed).
 * The first keep after remote deletion captures `activeSlots`; subsequent keeps while the
 * entity remains missing only intersect the captured set so no new slots are granted.
 * Leaving missing-frame recovery resets the captured set back to `null`.
 */
export function nextRetainedMissingSlots(
  previous: ReadonlySet<string> | null,
  activeSlots: ReadonlySet<string>,
  opts: { entityMissing: boolean; nextRetained: boolean },
): Set<string> | null {
  if (!opts.entityMissing || !opts.nextRetained) return null;
  if (previous === null) return new Set(activeSlots);
  const narrowed = new Set<string>();
  for (const slot of previous) {
    if (activeSlots.has(slot)) narrowed.add(slot);
  }
  return narrowed;
}

/**
 * Decide whether a specific edit slot inside `<OntoFrame>` is actionable. On a missing
 * entity (`entityMissing: true`), fresh edit entry points (including `slot: null` actions
 * such as removing an axiom or toggling a characteristic) remain locked; only the input
 * slots captured in `retainedSlots` when the user chose to keep an in-flight draft may
 * dispatch a recovery preview.
 */
export function canEditFrameSlot(state: FrameSlotEditInput): boolean {
  if (state.parentReadonly || state.hasConflict || !state.sourceSynced) return false;
  if (!state.entityMissing) return true;
  return (
    state.retainedDraft &&
    state.slot !== null &&
    state.retainedSlots !== null &&
    state.retainedSlots.has(state.slot)
  );
}

/**
 * Decide whether the Workbench frame dispatcher may open `OntoPreview` for a frame edit.
 * A missing-entity 404 (`frameMissing: true`) is allowed through ONLY when recovering a
 * draft kept across a remote deletion (`keptDraft: true` with a strictly older `mergeBase`),
 * so the dry run reaches the server's structured `409 coedit-conflict` (`entity-removed-remotely`)
 * flow. Freshly opened or discarded missing frames, as well as transport/server load failures
 * (`frameError`), stay blocked.
 */
export function canEditFrame(state: FrameEditGuardInput): boolean {
  const deletedDraftRecovery =
    state.frameMissing &&
    Boolean(state.keptDraft) &&
    state.mergeBase != null &&
    state.frameCommit != null &&
    state.mergeBase < state.frameCommit;
  const blockedByError = state.frameError !== null && !deletedDraftRecovery;
  const blockedByMissing = state.frameMissing && !deletedDraftRecovery;
  return !(
    state.readonly ||
    state.origin !== state.frameSource ||
    state.frameCommit !== state.summaryCommit ||
    state.frameFor !== state.selected ||
    blockedByError ||
    blockedByMissing
  );
}

/**
 * Classify an incoming remote entity update against the local editor's accepted axioms
 * and currently active draft targets (`activeDraftOfns`, the OFN strings of existing
 * axioms currently open for editing).
 *
 * Non-conflicting remote changes (even when the user has unsaved add-form drafts or is
 * editing a different axiom) return `'merged'` so the UI can apply them live without
 * clobbering unsaved local edits. If a remote change removes or alters an axiom the user
 * is actively editing, removes the entity's declaration / entity itself (`entityMissing`),
 * or changes the entity's kind (`kindChanged`), returns `'conflict'`.
 */
export function classifyRemoteEntityUpdate(
  baseItems: AxiomItem[],
  incomingItems: AxiomItem[],
  activeDraftOfns: ReadonlySet<string>,
  opts?: { entityMissing?: boolean; kindChanged?: boolean },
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

  const declarationRemoved = remoteRemoved.some((it) => it.type === 'Declaration');
  const entityRemoved = Boolean(opts?.entityMissing || declarationRemoved);
  const kindChanged = Boolean(opts?.kindChanged);

  if (remoteAdded.length === 0 && remoteRemoved.length === 0 && !entityRemoved && !kindChanged) {
    return {
      status: 'unchanged',
      remoteAdded,
      remoteRemoved,
      conflictingOfns: [],
      entityRemoved: false,
      kindChanged: false,
    };
  }

  const removedOfns = new Set(remoteRemoved.map((it) => it.ofn));
  const conflictingOfns: string[] = [];
  for (const draftOfn of activeDraftOfns) {
    if (removedOfns.has(draftOfn)) conflictingOfns.push(draftOfn);
  }
  conflictingOfns.sort();

  const isConflict = conflictingOfns.length > 0 || entityRemoved || kindChanged;
  return {
    status: isConflict ? 'conflict' : 'merged',
    remoteAdded,
    remoteRemoved,
    conflictingOfns,
    entityRemoved,
    kindChanged,
  };
}

/**
 * Filter a presence list to editors other than the current tab's active (and any in-flight
 * retiring) session identifier(s).
 */
export function otherEditors(
  editors: CoeditEditor[],
  selfSessionId: string | ReadonlySet<string>,
): CoeditEditor[] {
  if (typeof selfSessionId === 'string') {
    return editors.filter((e) => e.sessionId !== selfSessionId);
  }
  return editors.filter((e) => !selfSessionId.has(e.sessionId));
}

function defaultAbortableSleep(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve();
  return new Promise((resolve) => {
    const onAbort = () => {
      clearTimeout(t);
      resolve();
    };
    const t = setTimeout(() => {
      signal.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    signal.addEventListener('abort', onAbort, { once: true });
  });
}

/**
 * Start one co-editing room subscription (presence heartbeat + SSE stream + cleanup leave)
 * with its own fresh `sessionId`.
 *
 * Because each room instance mints a distinct `sessionId`, an unawaited or delayed
 * `DELETE /coedit/presence` from a previous effect cleanup can never remove a replacement
 * instance's presence session on the same room. Changing `canEdit` (`!readonly`) or
 * `drafting` updates the presence mode via heartbeat without tearing down the SSE stream.
 */
export function startCoeditRoom(
  opts: {
    target: string;
    entity: string;
    graph: string | null;
    canEdit: boolean;
    drafting: boolean;
    getDisplayName: () => string | undefined;
    getFrameCommit: () => number | null;
    ownCommits: ReadonlySet<number>;
    onEditors: (editors: CoeditEditor[]) => void;
    onStatus: (status: string | null) => void;
    onReload: () => void;
  },
  transport: CoeditRoomTransport = {},
): CoeditRoomHandle {
  const sessionId = (transport.createSessionId ?? createCoeditSessionId)();
  const doJoin = transport.join ?? joinPresence;
  const doLeave = transport.leave ?? leavePresence;
  const doStream = transport.stream ?? streamCoedit;
  const doSleep = transport.sleep ?? defaultAbortableSleep;
  const heartbeatIntervalMs = transport.heartbeatIntervalMs ?? 20_000;
  const reloadDebounceMs = transport.reloadDebounceMs ?? 150;

  const ctl = new AbortController();
  // A dataset write hint can overstate access to the selected branch or graph.
  // Keep a refusal across reconnects until the hint changes or the room is replaced.
  let editAccess = { canEdit: opts.canEdit, denied: false };
  let drafting = opts.drafting;
  let deltaTimer: ReturnType<typeof setTimeout> | undefined;
  let stopPromise: Promise<void> | null = null;
  // A reconnect reuses the room ID. Its stream and heartbeats need a fresh
  // lifetime so delayed replies from the previous connection cannot publish.
  let connection: AbortController | null = null;
  let heartbeatTimer: ReturnType<typeof setInterval> | undefined;
  let posted = false;
  // An answer that comes after the one to a later heartbeat is out of date.
  let sent = 0;
  let answered = 0;
  // The head of a snapshot that came before the page knew the head it shows.
  let unreconciledHead: number | null = null;

  function disconnect() {
    connection?.abort();
    connection = null;
    if (heartbeatTimer !== undefined && !ctl.signal.aborted) opts.onEditors([]);
    clearInterval(heartbeatTimer);
    heartbeatTimer = undefined;
  }

  function stop(): Promise<void> {
    if (stopPromise) return stopPromise;
    ctl.abort();
    disconnect();
    clearTimeout(deltaTimer);
    stopPromise = posted
      ? doLeave(opts.target, opts.entity, sessionId, opts.graph).catch(() => {})
      : Promise.resolve();
    return stopPromise;
  }

  function deny(status: string) {
    if (ctl.signal.aborted) return;
    void stop();
    opts.onEditors([]);
    opts.onStatus(status);
  }

  const scheduleReload = () => {
    clearTimeout(deltaTimer);
    deltaTimer = setTimeout(() => {
      if (ctl.signal.aborted) return;
      opts.onReload();
    }, reloadDebounceMs);
  };

  const reconcileHead = () => {
    if (unreconciledHead === null || ctl.signal.aborted) return;
    const shown = opts.getFrameCommit();
    if (shown === null) return;
    const stale = unreconciledHead > shown;
    unreconciledHead = null;
    if (stale) scheduleReload();
  };

  // Both the interval and the reconnect loop repeat requests for this room.
  const retry = new PollRetry();
  const sendHeartbeat = () => {
    const signal = connection?.signal;
    if (!signal || signal.aborted || heartbeatTimer === undefined || retry.deferred) return;
    posted = true;
    const beat = ++sent;
    const access = editAccess;
    const mode: PresenceMode = access.canEdit && !access.denied && drafting ? 'editing' : 'viewing';
    void doJoin(
      opts.target,
      {
        entity: opts.entity,
        graph: opts.graph,
        sessionId,
        displayName: opts.getDisplayName(),
        mode,
      },
      signal,
      retry,
    )
      .then((res) => {
        if (signal.aborted || beat < answered) return;
        answered = beat;
        opts.onEditors(res.editors);
      })
      .catch((error) => {
        if (signal.aborted || !(error instanceof ApiError)) return;
        if (mode === 'editing' && error.status === 403) {
          // Both read and write checks can return the same 403. Confirm viewing
          // once unless ending the draft already sent that heartbeat.
          if (access !== editAccess || access.denied) return;
          access.denied = true;
          if (drafting) sendHeartbeat();
          return;
        }
        if (error.status === 403 || error.status === 404)
          deny('Live co-editing stopped because presence is unavailable.');
      });
  };

  const runStream = async () => {
    let backoffMs = 1500;
    let first = true;
    while (!ctl.signal.aborted) {
      if (!first) {
        await doSleep(backoffMs, ctl.signal);
        if (ctl.signal.aborted) return;
        if (retry.deferred) continue;
        backoffMs = Math.min(backoffMs * 2, 15_000);
      }
      first = false;
      connection = new AbortController();
      const { signal } = connection;
      try {
        await doStream(
          opts.target,
          { entity: opts.entity, graph: opts.graph, sessionId },
          (ev) => {
            if (signal.aborted) return;
            if (ev.type === 'presence' && ev.action === 'snapshot') {
              backoffMs = 1500;
              opts.onStatus(null);
              // A filtered ontology head can succeed for an unreadable graph.
              // Only an admitted stream sends the opening presence snapshot.
              if (heartbeatTimer === undefined) {
                heartbeatTimer = setInterval(sendHeartbeat, heartbeatIntervalMs);
                sendHeartbeat();
              }
            }
            const frameCommit = opts.getFrameCommit();
            if (ev.type === 'presence' && ev.action === 'snapshot')
              unreconciledHead = frameCommit === null ? (ev.headCommit ?? null) : null;
            const act = nextCoeditAction(ev, {
              frameCommit,
              ownCommits: opts.ownCommits,
            });
            if (act.kind === 'presence') {
              opts.onEditors(act.editors);
              if (act.reload) scheduleReload();
            } else if (act.kind === 'reload') {
              if (act.editors) opts.onEditors(act.editors);
              scheduleReload();
            } else if (act.kind === 'stop') {
              deny(act.status);
            }
          },
          signal,
          retry,
        );
      } catch (e) {
        if (signal.aborted) return;
        const res = coeditStreamErrorAction(e);
        if (res.stop && res.status) deny(res.status);
      } finally {
        disconnect();
      }
    }
  };

  void runStream();

  return {
    sessionId,
    setCanEdit(next: boolean) {
      if (editAccess.canEdit === next) return;
      editAccess = { canEdit: next, denied: false };
      sendHeartbeat();
    },
    setDrafting(next: boolean) {
      if (drafting === next) return;
      drafting = next;
      sendHeartbeat();
    },
    reconcileHead,
    stop,
  };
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
